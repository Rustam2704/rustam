//! Logic of Claude Code's input box, free of any toolkit: screen rows in, decision out.
//!
//! A faithful translation of the pure part of the old hub's `ui/terminal.rs` (`hub/ui/terminal.rs`, GTK + vte4).
//! The window keeps what needs the terminal widget: reading the rows, the caret cell and the selection, sending the
//! returned bytes, waiting `INPUT_SETTLE` and subscribing to screen changes.

use std::time::Duration;

/// The prompt mark that opens Claude Code's input box.
// original:`hub/ui/terminal.rs:319`
pub const PROMPT: char = '\u{276F}'; // ❯

/// More arrow presses than a prompt can hold means the geometry is not what we think it is: do nothing.
// original:`hub/ui/terminal.rs:496`
pub const MAX_ARROWS: usize = 4000;
// original:`hub/ui/terminal.rs:497`
pub const ARROW_LEFT: &str = "\x1b[D";
// original:`hub/ui/terminal.rs:498`
pub const ARROW_RIGHT: &str = "\x1b[C";
/// What `DEL` sends (what VTE sends for Backspace).
// original:`hub/ui/terminal.rs:861`
pub const DEL: &str = "\x7f";

/// How long after Claude Code's input box shows up the text is put into it (owner 11.11: half a second).
// original:`hub/ui/terminal.rs:605`
pub const INPUT_SETTLE: Duration = Duration::from_millis(500);

/// What the owner is told when a paste into the input did not deliver.
// original:`hub/ui/terminal.rs:615`
pub const NOT_AT_INPUT: &str = "Claude is not at its input box in that session (a question or a menu is open); nothing was sent";

// original:`hub/ui/terminal.rs:320`
pub fn is_border(line: &str) -> bool {
    let s = line.trim();
    s.chars().count() >= 10 && s.chars().all(|c| c == '\u{2500}') // ─
}

/// The rule over Claude Code's input box: a plain rule (`is_border`), or the rule that carries the session's name near
/// its right end (`──────── sky-panel-8 ─`), as Claude Code draws it when started with `--name` — and rustam starts
/// every session so (Claude Code 2.1.322, 05.12). A row that begins with ten ─ and ends with one.
pub fn is_top_rule(line: &str) -> bool {
    let s = line.trim();
    s.chars().take_while(|&c| c == '\u{2500}').count() >= 10 && s.ends_with('\u{2500}')
}

/// Drops up to `n` leading blanks (space or no-break space) of a box row.
// original:`hub/ui/terminal.rs:325`
pub fn strip_indent(line: &str, n: usize) -> &str {
    let mut rest = line;
    for _ in 0..n {
        match rest.strip_prefix(' ').or_else(|| rest.strip_prefix('\u{a0}')) {
            Some(r) => rest = r,
            None => break,
        }
    }
    rest
}

/// Where Claude Code's input box sits on screen: (row of the ❯ prompt, row of the bottom ─ border). The box is
/// the row starting with ❯ down to the bottom border. `None` when no box is on screen. The one detector behind
/// Ctrl+Shift+A, copy-input.py's twin `draft_from_rows`, and click-to-move.
// original:`hub/ui/terminal.rs:333`
pub fn input_box_rows<R: ScreenRow>(rows: &[R]) -> Option<(usize, usize)> {
    let bottom = rows.iter().rposition(|l| is_border(l.text()))?;
    for i in (0..bottom).rev() {
        if rows[i].text().trim_start().starts_with(PROMPT) {
            return Some((i, bottom));
        }
        if is_top_rule(rows[i].text()) {
            return None;
        }
    }
    None
}

/// The input box on screen: (first row, last row with text, typed text). `None` when no box is on screen.
/// Mirrors draft_from_rows in copy-input.py.
// original:`hub/ui/terminal.rs:343`
pub fn draft_from_rows<R: ScreenRow>(rows: &[R]) -> Option<(usize, usize, String)> {
    let (prompt, bottom) = input_box_rows(rows)?;
    // Claude Code pads the box with no-break spaces (U+00A0), so "whitespace" here covers both
    let after = &rows[prompt].text().trim_start()[PROMPT.len_utf8()..];
    let mut out = vec![strip_indent(after, 1).trim_end().to_owned()];
    for line in &rows[prompt + 1..bottom] {
        out.push(strip_indent(line.text(), 2).trim_end().to_owned());
    }
    while out.len() > 1 && out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    let last = prompt + out.len() - 1;
    Some((prompt, last, out.join("\n").trim_end().to_owned()))
}

/// A screen row as the functions here read it: its text, and every character of it with the column it starts at and
/// the cells it takes. The terminal's rows carry the places its core gave the characters (`LaidRow`); a bare text
/// (`String`, `str`) is laid out by `cell_width`, the original's way.
pub trait ScreenRow {
    fn text(&self) -> &str;
    /// `(character, first column, cells)`; combining marks take 0 cells.
    fn cells(&self) -> Vec<(char, usize, usize)>;
    /// For each of `cells`, whether it is drawn faint (a program's hint, not text). A bare text carries no colour: none.
    fn faint(&self) -> Vec<bool> {
        vec![false; self.cells().len()]
    }
}

/// The original's layout of a bare text: the characters one after another, `cell_width` cells each.
fn laid_by_table(text: &str) -> Vec<(char, usize, usize)> {
    let mut col = 0;
    text.chars()
        .map(|c| {
            let width = cell_width(c);
            let cell = (c, col, width);
            col += width;
            cell
        })
        .collect()
}

impl ScreenRow for str {
    fn text(&self) -> &str {
        self
    }
    fn cells(&self) -> Vec<(char, usize, usize)> {
        laid_by_table(self)
    }
}

impl ScreenRow for String {
    fn text(&self) -> &str {
        self
    }
    fn cells(&self) -> Vec<(char, usize, usize)> {
        laid_by_table(self)
    }
}

/// A row laid out by the terminal's core: the characters with the columns and widths the core gave them (a wide
/// character's second cell is not a character).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaidRow {
    text: String,
    cells: Vec<(char, usize, usize)>,
    /// Which of `cells` the core drew faint (SGR 2).
    faint: Vec<bool>,
}

impl FromIterator<(char, usize, usize)> for LaidRow {
    fn from_iter<I: IntoIterator<Item = (char, usize, usize)>>(iter: I) -> Self {
        iter.into_iter().map(|(c, col, width)| (c, col, width, false)).collect()
    }
}

/// `(character, first column, cells, faint)`.
impl FromIterator<(char, usize, usize, bool)> for LaidRow {
    fn from_iter<I: IntoIterator<Item = (char, usize, usize, bool)>>(iter: I) -> Self {
        let (cells, faint): (Vec<(char, usize, usize)>, Vec<bool>) = iter.into_iter().map(|(c, col, width, faint)| ((c, col, width), faint)).unzip();
        Self { text: cells.iter().map(|&(c, ..)| c).collect(), cells, faint }
    }
}

impl ScreenRow for LaidRow {
    fn text(&self) -> &str {
        &self.text
    }
    fn cells(&self) -> Vec<(char, usize, usize)> {
        self.cells.clone()
    }
    fn faint(&self) -> Vec<bool> {
        self.faint.clone()
    }
}

/// Display width of a character in terminal cells: 0 for combining marks and joiners (they belong to the
/// character before them), 2 for East Asian wide and emoji, else 1. Enough for what gets typed in a prompt.
/// Only for rows that come as bare text; the terminal's rows carry the core's widths (`LaidRow`).
// original:`hub/ui/terminal.rs:502`
pub fn cell_width(c: char) -> usize {
    match c as u32 {
        0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05BD | 0x0610..=0x061A | 0x064B..=0x065F | 0x1AB0..=0x1AFF
        | 0x1DC0..=0x1DFF | 0x200B..=0x200F | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F => 0,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA000..=0xA4CF
        | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE6F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F | 0x1F680..=0x1F6FF | 0x1F900..=0x1F9FF | 0x1FA70..=0x1FAFF | 0x20000..=0x3FFFD => 2,
        _ => 1,
    }
}

/// One input-box row as Claude Code's caret sees it: the typed characters after the prompt / indent, each with the
/// cell column where it ends (wide characters take two cells; combining marks are not characters of their own).
// original:`hub/ui/terminal.rs:515`
pub struct BoxRow {
    pub cells: Vec<(char, usize)>,
    pub text_end: usize,
    /// The cells each of `cells` takes, as the row was laid out.
    widths: Vec<usize>,
}

// original:`hub/ui/terminal.rs:516`
pub fn is_blank(c: char) -> bool {
    c == ' ' || c == '\u{a0}'
}

// original:`hub/ui/terminal.rs:517`
pub fn parse_box_row<R: ScreenRow + ?Sized>(row: &R, first: bool) -> BoxRow {
    let mut all: Vec<(char, usize)> = Vec::new(); // (char, end column), zero-width marks left out
    let mut widths = Vec::new();
    for (c, start, w) in row.cells() {
        if w > 0 {
            all.push((c, start + w));
            widths.push(w);
        }
    }
    // prefix: first row = blanks, ❯, one blank; the other rows = two blanks (draft_from_rows strips the same)
    let mut skip = 0;
    if first {
        while all.get(skip).is_some_and(|(c, _)| is_blank(*c)) {
            skip += 1;
        }
        if all.get(skip).is_some_and(|(c, _)| *c == PROMPT) {
            skip += 1;
        }
        if all.get(skip).is_some_and(|(c, _)| is_blank(*c)) {
            skip += 1;
        }
    } else {
        for _ in 0..2 {
            if all.get(skip).is_some_and(|(c, _)| is_blank(*c)) {
                skip += 1;
            }
        }
    }
    let start = if skip == 0 { 0 } else { all[skip - 1].1 };
    let skip = skip.min(all.len());
    let mut body = &all[skip..];
    while body.last().is_some_and(|(c, _)| is_blank(*c)) {
        body = &body[..body.len() - 1];
    }
    let widths = &widths[skip..skip + body.len()];
    // a paste placeholder is one character of the draft: its cells go as one
    let chars: Vec<char> = body.iter().map(|&(c, _)| c).collect();
    let (mut cells, mut merged) = (Vec::with_capacity(body.len()), Vec::with_capacity(body.len()));
    let mut k = 0;
    while k < body.len() {
        let n = paste_placeholder(&chars[k..]).unwrap_or(1);
        cells.push((body[k].0, body[k + n - 1].1));
        merged.push(widths[k..k + n].iter().sum());
        k += n;
    }
    BoxRow { text_end: body.last().map_or(start, |(_, end)| *end), cells, widths: merged }
}

/// Claude Code shows a long paste in the input box as one placeholder — `[Pasted text #1 +29 lines]`, or
/// `[Pasted text #1]` for one long line — and its caret takes the placeholder as one character: one arrow press steps
/// over all of it and one Backspace removes it whole (checked on 2.1.322, 05.12). The characters of the placeholder
/// that `chars` begins with; `None` when it begins with none.
fn paste_placeholder(chars: &[char]) -> Option<usize> {
    const HEAD: &str = "[Pasted text #";
    let mut k = HEAD.chars().count();
    if chars.len() < k || !chars.iter().copied().take(k).eq(HEAD.chars()) {
        return None;
    }
    let digits = |from: usize| chars[from..].iter().take_while(|c| c.is_ascii_digit()).count();
    let n = digits(k);
    if n == 0 {
        return None;
    }
    k += n;
    let at = |k: usize, s: &str| chars.len() >= k + s.chars().count() && chars[k..].iter().copied().take(s.chars().count()).eq(s.chars());
    if at(k, "]") {
        return Some(k + 1);
    }
    if !at(k, " +") {
        return None;
    }
    k += 2;
    let n = digits(k);
    if n == 0 {
        return None;
    }
    k += n;
    ["lines]", "line]"].into_iter().find(|s| at(k, &format!(" {s}"))).map(|s| k + 1 + s.chars().count())
}

impl BoxRow {
    /// Column where the first character starts.
    // original:`hub/ui/terminal.rs:541`
    pub fn first_start(&self) -> usize {
        self.start(0)
    }
    /// Column where character `k` starts; the end of the text past the last one.
    pub fn start(&self, k: usize) -> usize {
        self.cells.get(k).map_or(self.text_end, |(_, end)| end - self.widths[k])
    }
    /// Cells of the last word of the row (the characters after its last blank).
    // original:`hub/ui/terminal.rs:543`
    pub fn tail_width(&self) -> usize {
        match self.cells.iter().rposition(|(c, _)| is_blank(*c)) {
            Some(i) => self.text_end - self.cells[i].1,
            None => self.text_end - self.first_start(),
        }
    }
    /// Cells of the first word of the row (the characters up to its first blank).
    // original:`hub/ui/terminal.rs:550`
    pub fn head_width(&self) -> usize {
        match self.cells.iter().take_while(|(c, _)| !is_blank(*c)).last() {
            Some((_, end)) => end - self.first_start(),
            None => 0,
        }
    }
}

/// Characters of the draft before the cell column `col` of a row: the typed characters ending at or before it, then
/// up to `virtual_blanks` trailing blanks the caret stands behind (they are not shown on screen).
// original:`hub/ui/terminal.rs:560`
pub fn char_index(row: &BoxRow, col: usize, virtual_blanks: usize) -> usize {
    if col <= row.text_end {
        row.cells.iter().filter(|(_, e)| *e <= col).count()
    } else {
        row.cells.len() + (col - row.text_end).min(virtual_blanks)
    }
}

/// Characters of the draft between the end of `row` and the start of `next`: 1 for a newline or a word wrap
/// (the blank it swallowed), 0 when the wrap split a word. The reasoning is in the doc of `caret_steps`.
// original:`hub/ui/terminal.rs:566`
pub fn join_chars(row: &BoxRow, next: &BoxRow, cols: usize) -> usize {
    let (wrap_at, row_width) = (cols.saturating_sub(2), cols.saturating_sub(4));
    if row.text_end + 1 < wrap_at {
        return 1;
    }
    usize::from(row.tail_width() + next.head_width() <= row_width)
}

/// How many arrow presses move Claude Code's caret from `caret` to `target` (both `(screen row, cell column)`):
/// negative = Left, positive = Right. `box_rows` is `(row of the ❯ prompt, row of the bottom border)` from
/// `input_box_rows`; `cols` the terminal width. `None` when the caret is not inside the box (Claude is not at its
/// prompt, e.g. a dialog or a menu is up) or the target is not on a row of the typed text (blank rows under the
/// draft, the border, anything outside the box).
///
/// The caret is counted in characters of the whole draft, which is what the arrow keys step over: a click on a
/// cell puts the caret before the character in it (or at the end of that row's text when the click is past it);
/// a wide character counts once whichever of its two cells is clicked. Rows are joined by one step when the
/// break is a newline or a word wrap (the blank it swallowed is a character of the draft), by none when the wrap
/// split a word. Claude Code wraps the draft at `cols - 2` cells (a 2-cell right margin) and moves a word that
/// does not fit down whole unless it is longer than a row, so a row that ends at the edge was split mid-word only
/// when its last word and the next row's first word together are longer than a row (`cols - 4` cells); a wide
/// character that did not fit in the last cell splits the same way. Rows that stop short of the edge by two
/// cells or more are newlines or word wraps. The one case the screen cannot settle is a row that is exactly
/// full by coincidence of a long word. Trailing blanks of the caret's own row (the caret stands after them)
/// are kept; on other rows they cannot be seen.
// original:`hub/ui/terminal.rs:589`
pub fn caret_steps<R: ScreenRow>(rows: &[R], box_rows: (usize, usize), caret: (usize, usize), target: (usize, usize), cols: usize) -> Option<i64> {
    let (first, end) = box_rows;
    if end > rows.len() || first >= end || !(first..end).contains(&caret.0) || !(first..end).contains(&target.0) {
        return None;
    }
    let parsed: Vec<BoxRow> = (first..end).map(|r| parse_box_row(&rows[r], r == first)).collect();
    let last_text = parsed.iter().rposition(|r| !r.cells.is_empty()).map_or(first, |i| first + i);
    if target.0 > last_text.max(caret.0) {
        return None;
    }
    // trailing blanks the caret stands behind on its own row
    let virtual_on = |r: usize| if r == caret.0 { caret.1.saturating_sub(parsed[r - first].text_end) } else { 0 };
    let len = |r: usize| parsed[r - first].cells.len() + virtual_on(r);
    let index = |r: usize, col: usize| char_index(&parsed[r - first], col, virtual_on(r));
    let join = |i: usize| join_chars(&parsed[i - first], &parsed[i + 1 - first], cols);
    let offset = |(r, col): (usize, usize)| -> usize { (first..r).map(|i| len(i) + join(i)).sum::<usize>() + index(r, col) };
    Some(offset(target) as i64 - offset(caret) as i64)
}

/// `1.` / `2)` numbered options: a menu or dialog that borrows the ❯ marker, not a typed prompt.
/// The pointer stands on a numbered option ("❯ 1. Yes"): a menu or a question, not the input box — unless the row
/// directly above is a rule. That is the input box with the owner's own text starting with a number ("❯ 1. first
/// point"): the input box has its top rule right above the ❯ row, a question has its header and its text between the
/// rule and the first option (both seen on screen, Claude Code 2.1.322, 12.11).
// original:`hub/ui/terminal.rs:672`
pub fn looks_like_menu<R: ScreenRow>(rows: &[R], prompt: usize) -> bool {
    if prompt.checked_sub(1).is_some_and(|above| is_top_rule(rows[above].text())) {
        return false;
    }
    let after = rows[prompt].text().trim_start()[PROMPT.len_utf8()..].trim_start_matches([' ', '\u{a0}']);
    let digits = after.chars().take_while(|c| c.is_ascii_digit()).count();
    digits > 0 && after[digits..].starts_with(['.', ')'])
}

/// A screen cell: `(row, column)`.
pub type Cell = (usize, usize);

/// The part of a selection that lies in the typed text of the input box: `(arrow presses that carry the caret to its
/// end, characters of the draft in it)`. `span` is the selection as the terminal's core holds it: its first and its
/// last selected cell, both included, in reading order. The original (`hub/ui/terminal.rs:798`) had only the selected
/// text and the cell of the button press, since VTE names no cells: it looked the text up in the rows around the
/// press, and a selection that carried the ❯ mark or a row's indent, or whose press stood past the end of a row, was
/// "not in the box", so the key went to the caret instead (owner 27.11). The core names the cells, so nothing is
/// looked up.
///
/// The two edges of the selection are places of the caret: before the first selected cell and after the last one
/// (after the whole character when the last cell is the first of a wide one: the core selects that character).
/// An edge on the ❯ mark or in a row's indent is the start of that row's text; an edge past the end of a row is the
/// end of its text (a selection that runs on into the next row takes the row break with it, as in a text field);
/// an edge below the draft (blank rows, the bottom rule, the status line) is the end of the draft; an edge on the
/// rule above the ❯ row is its start. A selection that begins higher, in the output, is not an edit of the draft.
/// The characters are counted by `caret_steps`, the same count the arrow keys step over, so the trailing blanks the
/// caret stands behind are in it. `None`: the caret is not in the box, the selection begins above it, or no
/// character of the draft is selected.
///
/// `whole_rows`: the selection was made by rows (a triple click). Rows taken whole go with a row break, as a line cut
/// from a text: the break after the last selected row, or, when that row ends the draft, the break before the first
/// one — so no empty row is left where they stood (owner 27.11). A draft of one row has no break to take.
pub fn selection_in_box<R: ScreenRow>(rows: &[R], box_rows: (usize, usize), caret: Cell, span: (Cell, Cell), cols: usize, whole_rows: bool) -> Option<(i64, usize)> {
    let (first, end) = box_rows;
    if end > rows.len() || first >= end {
        return None;
    }
    let (from, to) = span;
    let top = first - usize::from(first > 0 && is_top_rule(rows[first - 1].text()));
    if from.0 < top || to < from {
        return None;
    }
    // the last row of the draft: the last one with text, or the caret's own blank row under it (after Shift+Enter)
    let last = (first..end).rev().find(|&r| !parse_box_row(&rows[r], r == first).cells.is_empty()).unwrap_or(first).max(caret.0);
    let place = |(row, col): Cell| {
        if row < first {
            (first, 0)
        } else if row > last {
            (last, cols)
        } else {
            (row, col)
        }
    };
    // the column where the character in the last selected cell ends
    let after = |(row, col): Cell| {
        let wide_end = (first..end).contains(&row).then(|| parse_box_row(&rows[row], row == first)).and_then(|r| (0..r.cells.len()).find(|&k| r.start(k) <= col && col < r.cells[k].1).map(|k| r.cells[k].1));
        (row, wide_end.unwrap_or(col + 1))
    };
    let (start, end_place) = (place(from), place(after(to)));
    // only rows of the draft go with a break: rows taken on a rule, on the status line or on the blank rows under the
    // text are no rows of it (their edges fall on the draft's ends and select nothing)
    let of_draft = whole_rows && from.0 >= first && to.0 <= last;
    let (start, end_place) = match of_draft {
        true if end_place.0 < last => (start, (end_place.0 + 1, 0)),
        true if start.0 > first => ((start.0 - 1, cols), end_place),
        _ => (start, end_place),
    };
    let to_end = caret_steps(rows, box_rows, caret, end_place, cols)?;
    let to_start = caret_steps(rows, box_rows, caret, start, cols)?;
    let count = usize::try_from(to_end - to_start).ok().filter(|&n| n > 0)?;
    Some((to_end, count))
}

/// A plain click on a typed row of the input box → the arrow bytes that carry Claude Code's caret there.
/// `rows` are the visible screen rows top to bottom, `caret` the terminal cursor cell (`None` when scrolled out of
/// view), `click` the clicked cell `(row, column)`. `None` — nothing is sent: no box, a menu, caret out of view, the
/// click not on typed text, no move needed, or more than `MAX_ARROWS` presses.
// original:`hub/ui/terminal.rs:769` (move_caret_to_click)
pub fn click_to_move<R: ScreenRow>(rows: &[R], cols: usize, caret: Option<(usize, usize)>, click: (usize, usize)) -> Option<Vec<u8>> {
    let caret = caret?;
    let box_rows = input_box_rows(rows)?;
    if looks_like_menu(rows, box_rows.0) {
        return None;
    }
    let steps = caret_steps(rows, box_rows, caret, click, cols)?;
    let count = steps.unsigned_abs() as usize;
    if count == 0 || count > MAX_ARROWS {
        return None;
    }
    Some(if steps < 0 { ARROW_LEFT } else { ARROW_RIGHT }.repeat(count).into_bytes())
}

/// Backspace / Delete / typed text with a mouse selection standing: when the selection lies in the typed text of the
/// input box, the bytes that delete it there — arrows to the selection's end, then one `DEL` per selected character.
/// `caret` is the terminal cursor's cell (`None` when scrolled out of view), `span` the selection's first and last
/// cell as `selection_in_box` takes them (`None`: no selection that runs along the rows, or it is not all in view).
/// `None` — nothing is sent and the key behaves as usual.
// original:`hub/ui/terminal.rs:847` (delete_selection_in_box)
pub fn delete_selection<R: ScreenRow>(rows: &[R], cols: usize, caret: Option<Cell>, span: Option<(Cell, Cell)>) -> Option<Vec<u8>> {
    delete_span(rows, cols, caret, span, false)
}

/// `delete_selection` for a selection made by rows (a triple click): the rows go with a row break
/// (`selection_in_box`, `whole_rows`).
pub fn delete_selected_rows<R: ScreenRow>(rows: &[R], cols: usize, caret: Option<Cell>, span: Option<(Cell, Cell)>) -> Option<Vec<u8>> {
    delete_span(rows, cols, caret, span, true)
}

/// Ctrl+K as Claude Code reads it in any amount at once (a run of the bare control bytes is taken for pasted text
/// and dropped; checked on 2.1.322): removes the caret's line to its end, and at a line's end joins the next line.
pub const KILL_TO_LINE_END: &str = "\x1b[107;5u";
/// Ctrl+U likewise: removes the caret's line to its start, and at a line's start joins the line before.
pub const KILL_TO_LINE_START: &str = "\x1b[117;5u";

/// The bytes that delete the whole typed text of the input box (the box highlighted by Ctrl+Shift+A, then Backspace,
/// Delete, a typed character or a paste). `caret` is the terminal cursor's cell, `cols` the terminal width.
///
/// While the caret is in the box and the draft is within `MAX_ARROWS` characters: the arrows to the end of the draft
/// and one `DEL` per character, as a selection of all of it (`delete_selection`). Claude Code keeps nothing of what
/// `DEL` removes, so Ctrl+Y afterwards brings nothing of the draft back (RU-130(4); checked on 2.1.322, 01.12).
/// Blanks at the end of a row other than the caret's cannot be seen and so are not counted: they stay.
///
/// Else (a longer draft, the caret out of view), whatever its length and wherever the caret is: Claude Code's own
/// line removal, forward from the caret and then back. A line takes two presses (its text, its break) and has at
/// least one row of the box, so twice the box's rows each way reaches both ends; a press more removes nothing. Claude
/// Code puts what these remove in its kill ring, so Ctrl+Y brings it back.
/// `None`: no input box on screen, nothing typed, or a menu is up.
pub fn delete_draft<R: ScreenRow>(rows: &[R], cols: usize, caret: Option<Cell>) -> Option<Vec<u8>> {
    let (first, end) = input_box_rows(rows)?;
    if looks_like_menu(rows, first) || draft_from_rows(rows)?.2.is_empty() {
        return None;
    }
    // all of the draft: from the start of the ❯ row to the bottom rule under it
    if let Some(keys) = caret.and_then(|caret| arrows_and_dels(rows, (first, end), caret, ((first, 0), (end, 0)), cols, false)) {
        return Some(keys);
    }
    let presses = 2 * (end - first);
    Some([KILL_TO_LINE_END.repeat(presses), KILL_TO_LINE_START.repeat(presses)].concat().into_bytes())
}

fn delete_span<R: ScreenRow>(rows: &[R], cols: usize, caret: Option<Cell>, span: Option<(Cell, Cell)>, whole_rows: bool) -> Option<Vec<u8>> {
    let box_rows = input_box_rows(rows)?;
    if looks_like_menu(rows, box_rows.0) {
        return None;
    }
    arrows_and_dels(rows, box_rows, caret?, span?, cols, whole_rows)
}

/// The arrows to the end of the part of `span` in the draft and one `DEL` per character of it (`selection_in_box`);
/// `None` past `MAX_ARROWS` either way.
fn arrows_and_dels<R: ScreenRow>(rows: &[R], box_rows: (usize, usize), caret: Cell, span: (Cell, Cell), cols: usize, whole_rows: bool) -> Option<Vec<u8>> {
    let (steps, selected) = selection_in_box(rows, box_rows, caret, span, cols, whole_rows)?;
    let count = steps.unsigned_abs() as usize;
    if count > MAX_ARROWS || selected > MAX_ARROWS {
        return None;
    }
    let mut keys = if steps < 0 { ARROW_LEFT } else { ARROW_RIGHT }.repeat(count);
    keys.push_str(&DEL.repeat(selected));
    Some(keys.into_bytes())
}

/// What Ctrl+Shift+A does.
// original:`hub/ui/terminal.rs:303` (select_input_box)
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectBox {
    /// No box on screen: send Ctrl+A (`\x01`) to the session.
    SendCtrlA,
    /// The box is empty: tell the owner so.
    Empty,
    /// Highlight these screen rows (inclusive); `draft` is the typed text.
    Rows { first: usize, last: usize, draft: String },
}

// original:`hub/ui/terminal.rs:303` (select_input_box)
pub fn select_box<R: ScreenRow>(rows: &[R]) -> SelectBox {
    match draft_from_rows(rows) {
        None => SelectBox::SendCtrlA,
        Some((_, _, draft)) if draft.is_empty() => SelectBox::Empty,
        Some((first, last, draft)) => SelectBox::Rows { first, last, draft },
    }
}

/// The text in Claude Code's input box when the owner typed some: the box is on screen and is not a menu, and a row of it
/// holds a character in the normal colour besides the ❯ mark. An empty box shows a suggestion (`Try "…"`) drawn faint
/// (SGR 2), and a completion after typed text is faint too; typed text never is. So the colour tells them apart wherever
/// the caret stands (owner's Home key to the start of a typed draft included). `None`: no box, a menu, or only faint text.
pub fn typed_text<R: ScreenRow>(rows: &[R]) -> Option<String> {
    let (prompt, bottom) = input_box_rows(rows)?;
    if looks_like_menu(rows, prompt) {
        return None;
    }
    let (_, _, text) = draft_from_rows(rows)?;
    let typed = (prompt..bottom).any(|r| {
        let row = &rows[r];
        let mut mark = r == prompt;
        row.cells().into_iter().zip(row.faint()).any(|((c, _, cells), faint)| {
            if mark && c == PROMPT {
                mark = false;
                return false;
            }
            cells > 0 && !faint && !is_blank(c) && !c.is_whitespace()
        })
    });
    (typed && !text.is_empty()).then_some(text)
}

/// `true` while Claude Code shows its own input box (not a menu or a permission dialog) — the condition for pasting
/// text into it. `rows` must be the bottom of the content, so a view scrolled up into the history does not hide it.
// original:`hub/ui/terminal.rs:609` (input_box_on_screen)
pub fn input_ready<R: ScreenRow>(rows: &[R]) -> bool {
    input_box_rows(rows).is_some_and(|(prompt, _)| !looks_like_menu(rows, prompt))
}

#[cfg(test)]
mod tests {
    use super::*;
    const BORDER: &str = "────────────────────────────────────────";
    fn rows(s: &str) -> Vec<String> {
        s.split('\n').map(str::to_owned).collect()
    }
    // ---- tests of the original (hub/ui/terminal.rs:867-1105), expected values unchanged ----
    #[test]
    fn two_line_draft() {
        let screen = format!("output\n  more\n{BORDER}\n\u{276F} hello world\n  second line of the draft\n{BORDER}\n  bypass permissions on\n");
        assert_eq!(draft_from_rows(&rows(&screen)), Some((3, 4, "hello world\nsecond line of the draft".to_owned())));
    }
    /// Bare rows laid by the table, with the characters of `faint_from..` on row `faint_row` drawn faint.
    fn laid(s: &str, faint_row: usize, faint_from: usize) -> Vec<LaidRow> {
        s.lines()
            .enumerate()
            .map(|(r, line)| laid_by_table(line).into_iter().enumerate().map(|(k, (c, col, w))| (c, col, w, r == faint_row && k >= faint_from)).collect())
            .collect()
    }

    /// B2 (critic 1.12): what is typed in the box counts by its colour, wherever the caret stands: a faint suggestion in
    /// an empty box is not typed text; typed text is, with the caret at its very start too; a faint completion after it
    /// changes nothing; a menu and no box count as an empty box.
    #[test]
    fn typed_text_is_told_by_its_colour_not_by_the_caret() {
        let typed = laid(&format!("out\n{BORDER}\n\u{276F}\u{a0}alpha bravo\n  charlie\n{BORDER}\n  bypass permissions on\n"), 99, 0);
        assert_eq!(typed_text(&typed), Some("alpha bravo\ncharlie".to_owned()));
        let suggestion = laid(&format!("{BORDER}\n\u{276F}\u{a0}Try \"fix the tests\"\n{BORDER}\n"), 1, 2);
        assert_eq!(typed_text(&suggestion), None, "the faint suggestion of an empty box");
        let completed = laid(&format!("{BORDER}\n\u{276F}\u{a0}/he\u{a0}lp\n{BORDER}\n"), 1, 5);
        assert_eq!(typed_text(&completed).as_deref(), Some("/he\u{a0}lp"), "typed, then a faint completion");
        assert_eq!(typed_text(&laid(&format!("{BORDER}\n\u{276F}\u{a0}\n{BORDER}"), 99, 0)), None, "an empty box");
        assert_eq!(typed_text(&laid("no box here\n", 99, 0)), None);
        // a bare text carries no colour: its characters count as typed
        assert_eq!(typed_text(&rows(&format!("{BORDER}\n\u{276F} Try it\n{BORDER}\n"))).as_deref(), Some("Try it"));
    }
    #[test]
    fn empty_box() {
        assert_eq!(draft_from_rows(&rows(&format!("{BORDER}\n\u{276F} \n{BORDER}"))), Some((1, 1, String::new())));
    }
    #[test]
    fn blank_rows_inside_box_are_not_selected() {
        let screen = format!("{BORDER}\n\u{276F} one\n  two\n\n\n{BORDER}");
        assert_eq!(draft_from_rows(&rows(&screen)), Some((1, 2, "one\ntwo".to_owned())));
    }
    #[test]
    fn nbsp_padding_like_claude_code() {
        let screen = format!("{BORDER}\n\u{276F}\u{a0}hello\n\u{a0}\u{a0}more\u{a0}\n{BORDER}");
        assert_eq!(draft_from_rows(&rows(&screen)), Some((1, 2, "hello\nmore".to_owned())));
    }
    #[test]
    fn no_box() {
        assert_eq!(draft_from_rows(&rows("just a shell $ ")), None);
    }
    #[test]
    fn border_without_prompt() {
        assert_eq!(draft_from_rows(&rows(&format!("{BORDER}\ntext\n{BORDER}"))), None);
    }
    // ---- click-to-move arithmetic: rows are the screen rows, box = (prompt row, bottom border row) ----
    /// Screen with a 3-row filler above, the box rows, and the bottom border; returns (rows, box_rows).
    fn screen(box_lines: &[&str]) -> (Vec<String>, (usize, usize)) {
        let mut rows: Vec<String> = vec!["output".into(), "more output".into(), BORDER.into()];
        rows.extend(box_lines.iter().map(|l| l.to_string()));
        rows.push(BORDER.into());
        rows.push("  bypass permissions on".into());
        let b = input_box_rows(&rows).expect("box");
        (rows, b)
    }
    fn steps(box_lines: &[&str], caret: (usize, usize), target: (usize, usize), cols: usize) -> Option<i64> {
        let (rows, b) = screen(box_lines);
        caret_steps(&rows, b, (3 + caret.0, caret.1), (3 + target.0, target.1), cols)
    }
    #[test]
    fn click_same_row_moves_left_by_characters() {
        // "❯ hello world": text starts at column 2, caret after the d (column 13); click on the second l (column 5)
        assert_eq!(steps(&["\u{276F} hello world"], (0, 13), (0, 5), 80), Some(-8));
    }
    #[test]
    fn click_same_row_moves_right() {
        assert_eq!(steps(&["\u{276F} hello world"], (0, 2), (0, 8), 80), Some(6));
    }
    #[test]
    fn click_on_the_caret_cell_is_zero_steps() {
        assert_eq!(steps(&["\u{276F} hello world"], (0, 6), (0, 6), 80), Some(0));
    }
    #[test]
    fn click_past_the_end_of_the_text_goes_to_its_end() {
        assert_eq!(steps(&["\u{276F} hello world"], (0, 4), (0, 70), 80), Some(9));
    }
    #[test]
    fn click_on_the_prompt_goes_to_the_start() {
        assert_eq!(steps(&["\u{276F} hello"], (0, 7), (0, 0), 80), Some(-5));
        assert_eq!(steps(&["\u{276F} hello"], (0, 7), (0, 1), 80), Some(-5));
    }
    #[test]
    fn newline_between_rows_is_one_step() {
        // abc / def (typed with Shift+Enter): caret after f; click on b → f e d \n c b = 6 presses left
        assert_eq!(steps(&["\u{276F} abc", "  def"], (1, 5), (0, 3), 80), Some(-6));
        // and the way back: from b to e = b c \n d e... caret before b (col 3), click on e (row 1, col 3) = 4 right
        assert_eq!(steps(&["\u{276F} abc", "  def"], (0, 3), (1, 3), 80), Some(4));
    }
    #[test]
    fn nbsp_padding_is_not_text() {
        assert_eq!(steps(&["\u{276F}\u{a0}abc\u{a0}\u{a0}", "\u{a0}\u{a0}def\u{a0}"], (1, 5), (0, 3), 80), Some(-6));
    }
    #[test]
    fn word_wrap_swallowed_space_counts_one_step() {
        // 40 columns: Claude Code wraps at 38 and moves "world" down whole; its row ends well before the edge
        assert_eq!(steps(&["\u{276F} hello", "  world foo"], (1, 11), (0, 2), 40), Some(-(5 + 1 + 9)));
    }
    #[test]
    fn word_wrap_ending_exactly_at_the_edge_still_swallows_a_space() {
        // 20 columns: wrap at 18, rows hold 16 cells. "aaaa bbbb cc ddd" fills row 0 exactly, "eee fff" moves down
        let rows = ["\u{276F} aaaa bbbb cc ddd", "  eee fff"];
        assert_eq!(steps(&rows, (1, 9), (0, 2), 20), Some(-(16 + 1 + 7)));
        // the first word of the next row is short, so no word was split
        assert_eq!(steps(&rows, (0, 2), (1, 2), 20), Some(16 + 1));
    }
    #[test]
    fn word_split_at_the_edge_counts_no_step() {
        // 20 columns (rows hold 16): a 20-letter word cannot be moved down whole, so the wrap split it
        assert_eq!(steps(&["\u{276F} abcdefghijklmnop", "  qrst"], (1, 6), (0, 2), 20), Some(-20));
        assert_eq!(steps(&["\u{276F} abcdefghijklmnop", "  qrst"], (0, 2), (1, 4), 20), Some(18));
    }
    #[test]
    fn word_split_after_other_words_counts_no_step() {
        // 22 columns (rows hold 18): "ab " then a 20-letter word that starts on the first row and runs over
        assert_eq!(steps(&["\u{276F} ab cdefghijklmnopq", "  rstuv"], (1, 7), (0, 2), 22), Some(-(18 + 5)));
    }
    #[test]
    fn wide_characters_split_at_the_edge_without_a_swallowed_blank() {
        // 20 columns (rows hold 16): 8 wide characters fill the row; the 9th wraps
        let line0 = format!("\u{276F} {}", "\u{65e5}".repeat(8));
        let rows = [line0.as_str(), "  \u{65e5}\u{65e5}"];
        assert_eq!(steps(&rows, (1, 6), (0, 2), 20), Some(-10));
    }
    #[test]
    fn wide_characters_count_once_whichever_cell_is_clicked() {
        // 日 = cells 2-3, 本 = 4-5, 語 = 6-7, x = 8; caret after x (col 9)
        assert_eq!(steps(&["\u{276F} \u{65e5}\u{672c}\u{8a9e}x"], (0, 9), (0, 4), 80), Some(-3));
        assert_eq!(steps(&["\u{276F} \u{65e5}\u{672c}\u{8a9e}x"], (0, 9), (0, 5), 80), Some(-3));
        assert_eq!(steps(&["\u{276F} \u{65e5}\u{672c}\u{8a9e}x"], (0, 9), (0, 6), 80), Some(-2));
        assert_eq!(steps(&["\u{276F} \u{65e5}\u{672c}\u{8a9e}x"], (0, 2), (0, 8), 80), Some(3));
    }
    #[test]
    fn combining_marks_are_part_of_their_character() {
        // e + U+0301 (1 cell), x: two characters
        assert_eq!(steps(&["\u{276F} e\u{301}x"], (0, 4), (0, 2), 80), Some(-2));
    }
    #[test]
    fn caret_behind_trailing_spaces() {
        // "ab " typed: the row shows "❯ ab", the caret stands at column 5 behind the space
        assert_eq!(steps(&["\u{276F} ab"], (0, 5), (0, 2), 80), Some(-3)); // click on the a: a b ␠ = 3 presses
        assert_eq!(steps(&["\u{276F} ab"], (0, 5), (0, 3), 80), Some(-2)); // click on the b
        assert_eq!(steps(&["\u{276F} ab"], (0, 5), (0, 9), 80), Some(0));
    }
    #[test]
    fn caret_on_the_blank_row_after_shift_enter() {
        // "abc" then Shift+Enter: caret on the empty second row; click on the b
        assert_eq!(steps(&["\u{276F} abc", "  "], (1, 2), (0, 3), 80), Some(-3)); // ⏎ c b
        // clicking the blank row itself (the caret's row) is allowed and moves nothing
        assert_eq!(steps(&["\u{276F} abc", "  "], (1, 2), (1, 5), 80), Some(0));
    }
    #[test]
    fn blank_rows_under_the_draft_are_not_targets() {
        assert_eq!(steps(&["\u{276F} abc", "  ", "  "], (0, 5), (2, 3), 80), None);
    }
    #[test]
    fn caret_outside_the_box_means_not_at_the_prompt() {
        let (rows, b) = screen(&["\u{276F} abc"]);
        assert_eq!(caret_steps(&rows, b, (0, 3), (3, 3), 80), None); // caret in the output above
        assert_eq!(caret_steps(&rows, b, (3, 3), (0, 3), 80), None); // target above the box
        assert_eq!(caret_steps(&rows, b, (3, 3), (b.1, 3), 80), None); // target on the bottom border
        assert_eq!(caret_steps(&rows, b, (3, 3), (b.1 + 1, 3), 80), None); // target on the status line
    }
    #[test]
    fn menu_with_numbered_options_is_not_a_prompt() {
        let rows: Vec<String> = ["\u{276F} 1. Yes", "  2. No", BORDER].iter().map(|s| s.to_string()).collect();
        assert!(looks_like_menu(&rows, 0));
        let rows: Vec<String> = ["\u{276F} 12) first", BORDER].iter().map(|s| s.to_string()).collect();
        assert!(looks_like_menu(&rows, 0));
        let rows: Vec<String> = ["\u{276F} fix 1. the bug", BORDER].iter().map(|s| s.to_string()).collect();
        assert!(!looks_like_menu(&rows, 0));
        let rows: Vec<String> = ["\u{276F} ", BORDER].iter().map(|s| s.to_string()).collect();
        assert!(!looks_like_menu(&rows, 0));
        // the two real screens of Claude Code 2.1.322 (12.11): the owner's own numbered text in the input box …
        let own: Vec<String> = [BORDER, "\u{276F} 1. first item of a list", BORDER, "  \u{23F5}\u{23F5} bypass permissions on"].iter().map(|s| s.to_string()).collect();
        assert_eq!(input_box_rows(&own), Some((1, 2)));
        assert!(!looks_like_menu(&own, 1), "a draft that starts with a number is still the input box");
        // … and a question: header and text stand between the rule and the first option
        let question: Vec<String> = [BORDER, " \u{2610} Color", "", "Pick a color", "", "\u{276F} 1. Red", "     Choose red", "  2. Blue", "  3. Type something.", BORDER, "  4. Chat about this"]
            .iter().map(|s| s.to_string()).collect();
        assert_eq!(input_box_rows(&question), Some((5, 9)));
        assert!(looks_like_menu(&question, 5), "nothing is sent into a question");
    }
    /// Owner 05.12: rustam names every session, and Claude Code then writes the name into the rule over the box. A draft
    /// that starts with a number under that rule is still the input box.
    #[test]
    fn the_rule_with_the_sessions_name_is_the_rule_over_the_box() {
        let named = format!("{BORDER} sky-panel-8 \u{2500}");
        assert!(is_top_rule(&named) && is_top_rule(BORDER) && !is_border(&named));
        assert!(!is_top_rule("\u{2500}\u{2500} short \u{2500}") && !is_top_rule(&format!("{BORDER} name")));
        let own: Vec<String> = [named.as_str(), "\u{276F}\u{a0}2. Звуковой режим", BORDER].iter().map(|s| s.to_string()).collect();
        assert_eq!(input_box_rows(&own), Some((1, 2)));
        assert!(!looks_like_menu(&own, 1));
        assert_eq!(typed_text(&own).as_deref(), Some("2. Звуковой режим"));
        // the upward look for the ❯ row stops at that rule: a ❯ of the output above it is not the box
        let empty: Vec<String> = ["\u{276F} earlier prompt", named.as_str(), "no prompt mark", BORDER].iter().map(|s| s.to_string()).collect();
        assert_eq!(input_box_rows(&empty), None);
    }
    #[test]
    fn a_paste_placeholder_is_one_character() {
        let n = |s: &str| paste_placeholder(&s.chars().collect::<Vec<_>>());
        assert_eq!(n("[Pasted text #1 +29 lines]cd"), Some(26));
        assert_eq!(n("[Pasted text #12]"), Some(17));
        assert_eq!(n("[Pasted text #2 +1 line] x"), Some(24));
        for no in ["[Pasted text #]", "[Pasted text #1 +lines]", "[Pasted text #1 +3 lines", "[Pasted text", "Pasted text #1]"] {
            assert_eq!(n(no), None, "{no}");
        }
        // `ab`, the placeholder, `cd`: five characters; the caret after `d`, a click on `b` = 4 Left
        let row = "\u{276F}\u{a0}ab[Pasted text #1 +29 lines]cd";
        assert_eq!(parse_box_row(row, true).cells.len(), 5);
        assert_eq!(steps(&[row], (0, 32), (0, 3), 100), Some(-4));
        assert_eq!(steps(&[row], (0, 32), (0, 12), 100), Some(-3), "inside the placeholder: before it");
        assert_eq!(steps(&[row], (0, 2), (0, 30), 100), Some(3), "after it");
    }
    #[test]
    fn box_rows_are_prompt_and_bottom_border() {
        let (_, b) = screen(&["\u{276F} abc", "  def"]);
        assert_eq!(b, (3, 5));
        assert_eq!(input_box_rows(&rows("just a shell $ ")), None);
    }

    // ---- selection in the input box: the core's cells → arrows to its end and the characters in it ----
    /// The box rows start at screen row 3; cells and the caret are given as `(row of the box, column)`.
    fn sel(box_lines: &[&str], caret: Cell, from: Cell, to: Cell, cols: usize) -> Option<(i64, usize)> {
        let (rows, b) = screen(box_lines);
        selection_in_box(&rows, b, (3 + caret.0, caret.1), ((3 + from.0, from.1), (3 + to.0, to.1)), cols, false)
    }
    #[test]
    fn selection_inside_a_row() {
        // "hello world": text from column 2, the caret after the d (column 13). "lo wo" = columns 5..=9: its end is
        // 3 presses left of the caret, 5 characters
        assert_eq!(sel(&["\u{276F} hello world"], (0, 13), (0, 5), (0, 9), 80), Some((-3, 5)));
        // the caret before the selection: 8 presses right to its end
        assert_eq!(sel(&["\u{276F} hello world"], (0, 2), (0, 5), (0, 9), 80), Some((8, 5)));
        // the caret at its end already
        assert_eq!(sel(&["\u{276F} aa aa"], (0, 7), (0, 5), (0, 6), 80), Some((0, 2)));
    }
    #[test]
    fn selection_from_the_prompt_mark_or_the_indent_is_from_the_start_of_the_text() {
        // owner 27.11: a drag that began on the ❯ or on the blank after it selects "❯ hello" — the hello is the draft's
        assert_eq!(sel(&["\u{276F} hello world"], (0, 13), (0, 0), (0, 6), 80), Some((-6, 5)));
        assert_eq!(sel(&["\u{276F} hello world"], (0, 13), (0, 1), (0, 6), 80), Some((-6, 5)));
        // the same on a continuation row: its two blanks are not text
        assert_eq!(sel(&["\u{276F} abc", "  def"], (1, 5), (1, 0), (1, 3), 80), Some((-1, 2)));
        // the mark and its blank alone are no character of the draft
        assert_eq!(sel(&["\u{276F} hello world"], (0, 13), (0, 0), (0, 1), 80), None);
    }
    #[test]
    fn selection_past_the_end_of_a_row_ends_with_its_text() {
        // dragged from "world" to the blank cells right of the text
        assert_eq!(sel(&["\u{276F} hello world"], (0, 13), (0, 8), (0, 60), 80), Some((0, 5)));
        // only blank cells past the text: nothing of the draft
        assert_eq!(sel(&["\u{276F} hello world"], (0, 13), (0, 20), (0, 60), 80), None);
        // the trailing blanks the caret stands behind are characters: "ab  " typed, the caret at column 6
        assert_eq!(sel(&["\u{276F} ab"], (0, 6), (0, 3), (0, 60), 80), Some((0, 3)));
        assert_eq!(sel(&["\u{276F} ab"], (0, 6), (0, 3), (0, 4), 80), Some((-1, 2)));
    }
    #[test]
    fn selection_across_rows_counts_the_break() {
        // c, newline, d, e: from the c (row 0, column 4) to the e (row 1, column 3); the caret after the f
        assert_eq!(sel(&["\u{276F} abc", "  def"], (1, 5), (0, 4), (1, 3), 80), Some((-1, 4)));
        // to the next row's indent only: the c and the row break
        assert_eq!(sel(&["\u{276F} abc", "  def"], (1, 5), (0, 4), (1, 1), 80), Some((-3, 2)));
        // from the blank cells after "abc": the break and "de"
        assert_eq!(sel(&["\u{276F} abc", "  def"], (1, 5), (0, 30), (1, 3), 80), Some((-1, 3)));
        // 20 columns (rows hold 16): the wrap split the 20-letter word, so o p | q r are four neighbours
        assert_eq!(sel(&["\u{276F} abcdefghijklmnop", "  qrst"], (1, 6), (0, 16), (1, 3), 20), Some((-2, 4)));
        // and a wrap that swallowed a blank counts it: "ddd", the blank, "eee"
        assert_eq!(sel(&["\u{276F} aaaa bbbb cc ddd", "  eee fff"], (1, 9), (0, 15), (1, 4), 20), Some((-4, 7)));
    }
    #[test]
    fn selection_of_whole_rows() {
        // a triple click takes the row from its first to its last cell
        assert_eq!(sel(&["\u{276F} abc", "  def"], (1, 5), (0, 0), (0, 79), 80), Some((-4, 3)));
        assert_eq!(sel(&["\u{276F} abc", "  def"], (1, 5), (1, 0), (1, 79), 80), Some((0, 3)));
        // the whole draft, dragged from the mark down to under the last row
        assert_eq!(sel(&["\u{276F} abc", "  def"], (1, 5), (0, 0), (1, 79), 80), Some((0, 7)));
    }
    #[test]
    fn selection_that_ends_below_the_draft_ends_with_it() {
        let (rows, b) = screen(&["\u{276F} hello world", "  again"]);
        let caret = (b.0 + 1, 7);
        // from "world" down to the bottom rule and to the status line under it: "world", the break, "again"
        for row in b.1..rows.len() {
            assert_eq!(selection_in_box(&rows, b, caret, ((b.0, 8), (row, 10)), 80, false), Some((0, 11)), "end on row {row}");
        }
        // begun on the rule above the ❯ row: from the start of the draft
        assert_eq!(selection_in_box(&rows, b, caret, ((b.0 - 1, 30), (b.0, 6)), 80, false), Some((-12, 5)));
        // the caret's own blank row under the text (Shift+Enter) is a row of the draft: its break is selected too
        let (rows, b) = screen(&["\u{276F} abc", "  "]);
        assert_eq!(selection_in_box(&rows, b, (b.0 + 1, 2), ((b.0, 2), (b.1, 5)), 80, false), Some((0, 4)));
    }
    #[test]
    fn selection_not_of_the_draft_is_none() {
        let (rows, b) = screen(&["\u{276F} hello world", "  again"]);
        let caret = (b.0 + 1, 7);
        // begun in the output above the box: it carries output, the draft keeps its text
        for row in 0..b.0 - 1 {
            assert_eq!(selection_in_box(&rows, b, caret, ((row, 2), (b.0, 6)), 80, false), None, "begins on row {row}");
        }
        // wholly under the draft
        assert_eq!(selection_in_box(&rows, b, caret, ((b.1, 0), (b.1 + 1, 10)), 80, false), None);
        // the caret is not in the box: Claude Code is not at its prompt
        assert_eq!(selection_in_box(&rows, b, (0, 3), ((b.0, 2), (b.0, 6)), 80, false), None);
        // an empty box has nothing to delete
        let (rows, b) = screen(&["\u{276F} "]);
        assert_eq!(selection_in_box(&rows, b, (b.0, 2), ((b.0, 0), (b.0, 79)), 80, false), None);
    }
    #[test]
    fn selection_takes_a_wide_character_whole() {
        // 日 = cells 2-3, 本 = 4-5, 語 = 6-7, x = 8; the caret after the x (column 9). 本語 selected = cells 4..=7
        assert_eq!(sel(&["\u{276F} \u{65e5}\u{672c}\u{8a9e}x"], (0, 9), (0, 4), (0, 7), 80), Some((-1, 2)));
        // begun on the second cell of 本: the character is in
        assert_eq!(sel(&["\u{276F} \u{65e5}\u{672c}\u{8a9e}x"], (0, 9), (0, 5), (0, 7), 80), Some((-1, 2)));
        // ended on the first cell of 語 (critic 27.11, B3: the core's selection ends there and its text has the 語)
        assert_eq!(sel(&["\u{276F} \u{65e5}\u{672c}\u{8a9e}x"], (0, 9), (0, 4), (0, 6), 80), Some((-1, 2)));
        // a wide character alone, picked by its first cell
        assert_eq!(sel(&["\u{276F} \u{65e5}\u{672c}\u{8a9e}x"], (0, 9), (0, 2), (0, 2), 80), Some((-3, 1)));
    }

    // ---- new: the decisions that were GTK calls in the original ----
    fn question() -> Vec<String> {
        [BORDER, " \u{2610} Color", "", "Pick a color", "", "\u{276F} 1. Red", "     Choose red", "  2. Blue", "  3. Type something.", BORDER, "  4. Chat about this"]
            .iter().map(|s| s.to_string()).collect()
    }
    fn keys(left: usize, right: usize, del: usize) -> Vec<u8> {
        format!("{}{}{}", ARROW_LEFT.repeat(left), ARROW_RIGHT.repeat(right), DEL.repeat(del)).into_bytes()
    }

    #[test]
    fn click_to_move_sends_arrows() {
        let (r, _) = screen(&["\u{276F} hello world"]);
        // caret after the d (column 13), click on the second l (column 5): 8 Left
        assert_eq!(click_to_move(&r, 80, Some((3, 13)), (3, 5)), Some(keys(8, 0, 0)));
        // caret at the start, click on column 8: 6 Right
        assert_eq!(click_to_move(&r, 80, Some((3, 2)), (3, 8)), Some(keys(0, 6, 0)));
    }
    #[test]
    fn click_to_move_refuses() {
        let (r, _) = screen(&["\u{276F} hello world"]);
        assert_eq!(click_to_move(&r, 80, None, (3, 5)), None); // caret out of view
        assert_eq!(click_to_move(&r, 80, Some((3, 6)), (3, 6)), None); // no move needed
        assert_eq!(click_to_move(&r, 80, Some((3, 6)), (0, 3)), None); // click in the output above
        let q = question();
        assert_eq!(click_to_move(&q, 80, Some((5, 5)), (5, 3)), None); // a question is up
    }
    #[test]
    fn delete_selection_sends_arrows_and_dels() {
        let (r, _) = screen(&["\u{276F} hello world"]);
        // "lo wo" = columns 5..=9, the caret stands after the d (column 13): 3 Left, 5 DEL
        assert_eq!(delete_selection(&r, 80, Some((3, 13)), Some(((3, 5), (3, 9)))), Some(keys(3, 0, 5)));
        // the caret before the selection: 8 Right, 5 DEL
        assert_eq!(delete_selection(&r, 80, Some((3, 2)), Some(((3, 5), (3, 9)))), Some(keys(0, 8, 5)));
        // the whole row from the ❯ mark to the edge (owner 27.11): no move, 11 DEL
        assert_eq!(delete_selection(&r, 80, Some((3, 13)), Some(((3, 0), (3, 79)))), Some(keys(0, 0, 11)));
        // caret already at the selection's end: only DEL
        let (r, _) = screen(&["\u{276F} aa aa"]);
        assert_eq!(delete_selection(&r, 80, Some((3, 7)), Some(((3, 5), (3, 6)))), Some(keys(0, 0, 2)));
    }
    /// Owner 27.11: a triple click on a row of the draft and Backspace left an empty row — the row's text went, its
    /// break stayed. Rows taken whole go with a break: the one after them, or before them at the draft's end.
    #[test]
    fn rows_selected_whole_go_with_a_row_break() {
        // "one\ntwo\nthree": the caret after "three" (13 characters before it)
        let (r, b) = screen(&["\u{276F} one", "  two", "  three"]);
        let whole = |row: usize, by_rows: bool| selection_in_box(&r, b, (5, 7), ((row, 0), (row, 79)), 80, by_rows);
        assert_eq!(whole(4, false), Some((-6, 3)), "a drag over the row's text: the text alone");
        assert_eq!(whole(4, true), Some((-5, 4)), "the middle row and the break after it");
        assert_eq!(whole(3, true), Some((-9, 4)), "the first row and the break after it");
        assert_eq!(whole(5, true), Some((0, 6)), "the last row and the break before it");
        assert_eq!(delete_selected_rows(&r, 80, Some((5, 7)), Some(((4, 0), (4, 79)))), Some(keys(5, 0, 4)));
        // an empty row between two: the row itself is the break
        let (r, b) = screen(&["\u{276F} one", "", "  three"]);
        assert_eq!(selection_in_box(&r, b, (5, 7), ((4, 0), (4, 79)), 80, true), Some((-5, 1)));
        // rows that are not the draft's take nothing (critic 27.11, A1): the rule above, the rule below, the status line
        let (r, b) = screen(&["\u{276F} one", "  two", "  three"]);
        for row in [b.0 - 1, b.1, b.1 + 1] {
            assert_eq!(selection_in_box(&r, b, (5, 7), ((row, 0), (row, 79)), 80, true), None, "row {row}");
        }
        // a draft of one row has no break to take
        let (r, b) = screen(&["\u{276F} hello world"]);
        assert_eq!(selection_in_box(&r, b, (3, 13), ((3, 0), (3, 79)), 80, true), Some((0, 11)));
    }
    /// Owner 27.11: the box highlighted by Ctrl+Shift+A is emptied by Backspace — every character of the draft.
    /// RU-130(4): by arrows and DEL, which Claude Code keeps no copy of (Ctrl+Y brought back what Ctrl+K/Ctrl+U took).
    /// Claude Code's line editor as the keys rustam sends act on it (2.1.322, checked by sending them to the program):
    /// Left and Right move the caret a character, DEL removes the one before it, Ctrl+K removes to the line's end and at
    /// a line's end joins the next line, Ctrl+U removes to the line's start and at a line's start joins the line before.
    /// The draft as its characters and the caret's index; what is left of it after `keys`.
    fn typed_after(draft: &str, caret: usize, keys: &[u8]) -> String {
        let (mut text, mut at, mut rest) = (draft.chars().collect::<Vec<char>>(), caret, keys);
        while !rest.is_empty() {
            let key = [ARROW_LEFT, ARROW_RIGHT, DEL, KILL_TO_LINE_END, KILL_TO_LINE_START].into_iter().find(|k| rest.starts_with(k.as_bytes())).unwrap_or_else(|| panic!("a key Claude Code was not checked with: {rest:?}"));
            rest = &rest[key.len()..];
            match key {
                ARROW_LEFT => at = at.saturating_sub(1),
                ARROW_RIGHT => at = (at + 1).min(text.len()),
                DEL if at > 0 => { at -= 1; text.remove(at); }
                KILL_TO_LINE_END if text.get(at) == Some(&'\n') => { text.remove(at); }
                KILL_TO_LINE_END => { let end = text[at..].iter().position(|c| *c == '\n').map_or(text.len(), |n| at + n); text.drain(at..end); }
                KILL_TO_LINE_START if at > 0 && text[at - 1] == '\n' => { at -= 1; text.remove(at); }
                KILL_TO_LINE_START => { let start = text[..at].iter().rposition(|c| *c == '\n').map_or(0, |n| n + 1); text.drain(start..at); at = start; }
                _ => {}
            }
        }
        text.into_iter().collect()
    }
    /// The box of a draft of these lines, each on its own row (the first after `❯ `, the others indented two), and every
    /// place the caret can stand in it: (index in the draft, its cell on the screen).
    fn draft_screen(lines: &[&str]) -> (Vec<String>, Vec<(usize, Cell)>) {
        let shown: Vec<String> = lines.iter().enumerate().map(|(k, l)| format!("{}{l}", if k == 0 { "\u{276F} " } else { "  " })).collect();
        let (rows, _) = screen(&shown.iter().map(String::as_str).collect::<Vec<_>>());
        let mut places = Vec::new();
        let mut index = 0;
        for (k, line) in lines.iter().enumerate() {
            for col in 0..=line.chars().count() { places.push((index + col, (3 + k, 2 + col))); }
            index += line.chars().count() + 1;
        }
        (rows, places)
    }
    /// Owner 27.11: the box highlighted by Ctrl+Shift+A is emptied by Backspace — every character of the draft, wherever
    /// the caret stands. RU-130(4): by arrows and DEL, which Claude Code keeps no copy of (Ctrl+Y brought back what
    /// Ctrl+K/Ctrl+U took); past `MAX_ARROWS` characters or with the caret out of view, by Ctrl+K and Ctrl+U. RU-130(6):
    /// judged by what the keys leave of the draft, not by the count of keys.
    #[test]
    fn delete_draft_removes_all_that_is_typed() {
        let (r, _) = screen(&["\u{276F} hello world"]);
        assert_eq!(delete_draft(&r, 80, Some((3, 13))), Some(keys(0, 0, 11)), "the caret at the end: 11 DEL, no kill key");
        let long = "w".repeat(77);
        let many: Vec<&str> = std::iter::once("start").chain(std::iter::repeat_n(long.as_str(), 60)).collect();
        assert!(many.iter().map(|l| l.len() + 1).sum::<usize>() > MAX_ARROWS);
        for lines in [&["hello world"][..], &["one", "two"], &["first line here", "", "third one", "x"], &many] {
            let draft = lines.join("\n");
            let (r, places) = draft_screen(lines);
            for &(index, cell) in places.iter().step_by(if lines.len() > 4 { 397 } else { 1 }) {
                let sent = delete_draft(&r, 80, Some(cell)).expect("a draft");
                assert_eq!(typed_after(&draft, index, &sent), "", "{lines:?}, the caret at {cell:?}");
                let has = |key: &str| sent.windows(key.len()).any(|w| w == key.as_bytes());
                assert_eq!(has(KILL_TO_LINE_END) || has(KILL_TO_LINE_START), draft.chars().count() > MAX_ARROWS, "kill keys only past the limit");
                // the caret out of view or not in the box: the keys do not depend on where it is
                for caret in [None, Some((0, 3))] {
                    let sent = delete_draft(&r, 80, caret).expect("a draft");
                    assert_eq!(typed_after(&draft, index, &sent), "", "{lines:?}, the program's caret at {index}, {caret:?} on the screen");
                }
            }
        }
        let (r, _) = screen(&["\u{276F} "]);
        assert_eq!(delete_draft(&r, 80, Some((3, 2))), None, "nothing is typed");
        assert_eq!(delete_draft(&question(), 80, Some((5, 5))), None, "a question is up");
    }
    #[test]
    fn delete_selection_leaves_the_key_alone() {
        let (r, _) = screen(&["\u{276F} aa aa"]);
        assert_eq!(delete_selection(&r, 80, Some((3, 7)), None), None); // no selection along the rows
        assert_eq!(delete_selection(&r, 80, None, Some(((3, 5), (3, 6)))), None); // caret out of view
        assert_eq!(delete_selection(&r, 80, Some((3, 7)), Some(((0, 0), (0, 5)))), None); // selected in the output
        let q = question();
        assert_eq!(delete_selection(&q, 80, Some((5, 5)), Some(((5, 5), (5, 7)))), None); // a question is up
    }
    #[test]
    fn select_box_decides() {
        let screen_text = format!("output\n  more\n{BORDER}\n\u{276F} hello world\n  second line of the draft\n{BORDER}\n  bypass permissions on\n");
        assert_eq!(select_box(&rows(&screen_text)), SelectBox::Rows { first: 3, last: 4, draft: "hello world\nsecond line of the draft".to_owned() });
        let one = format!("{BORDER}\n\u{276F} one\n  two\n\n\n{BORDER}");
        assert_eq!(select_box(&rows(&one)), SelectBox::Rows { first: 1, last: 2, draft: "one\ntwo".to_owned() });
        assert_eq!(select_box(&rows(&format!("{BORDER}\n\u{276F} \n{BORDER}"))), SelectBox::Empty);
        assert_eq!(select_box(&rows("just a shell $ ")), SelectBox::SendCtrlA);
        assert_eq!(select_box(&rows(&format!("{BORDER}\ntext\n{BORDER}"))), SelectBox::SendCtrlA);
    }
    #[test]
    fn input_ready_only_at_the_input_box() {
        let (r, _) = screen(&["\u{276F} hello"]);
        assert!(input_ready(&r));
        let own: Vec<String> = [BORDER, "\u{276F} 1. first item of a list", BORDER, "  \u{23F5}\u{23F5} bypass permissions on"].iter().map(|s| s.to_string()).collect();
        assert!(input_ready(&own)); // a draft that starts with a number is still the input box
        assert!(!input_ready(&question()));
        assert!(!input_ready(&rows("just a shell $ ")));
    }
}
