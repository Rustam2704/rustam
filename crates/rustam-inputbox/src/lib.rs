//! Logic of Claude Code's input box, free of any toolkit: screen rows in, decision out.
//!
//! A faithful translation of the pure part of the old hub's `ui/terminal.rs` (`hub/ui/terminal.rs`, GTK + vte4).
//! The window keeps what needs the terminal widget: reading the rows, the caret cell and the selection, sending the
//! returned bytes, waiting `INPUT_SETTLE` and subscribing to screen changes.

use std::time::Duration;

/// The prompt mark that opens Claude Code's input box.
// оригинал: `hub/ui/terminal.rs:319`
pub const PROMPT: char = '\u{276F}'; // ❯

/// More arrow presses than a prompt can hold means the geometry is not what we think it is: do nothing.
// оригинал: `hub/ui/terminal.rs:496`
pub const MAX_ARROWS: usize = 4000;
// оригинал: `hub/ui/terminal.rs:497`
pub const ARROW_LEFT: &str = "\x1b[D";
// оригинал: `hub/ui/terminal.rs:498`
pub const ARROW_RIGHT: &str = "\x1b[C";
/// What `DEL` sends (what VTE sends for Backspace).
// оригинал: `hub/ui/terminal.rs:861`
pub const DEL: &str = "\x7f";

/// How long after Claude Code's input box shows up the text is put into it (owner 11.11: half a second).
// оригинал: `hub/ui/terminal.rs:605`
pub const INPUT_SETTLE: Duration = Duration::from_millis(500);

/// What the owner is told when a paste into the input did not deliver.
// оригинал: `hub/ui/terminal.rs:615`
pub const NOT_AT_INPUT: &str = "Claude is not at its input box in that session (a question or a menu is open); nothing was sent";

// оригинал: `hub/ui/terminal.rs:320`
pub fn is_border(line: &str) -> bool {
    let s = line.trim();
    s.chars().count() >= 10 && s.chars().all(|c| c == '\u{2500}') // ─
}

/// Drops up to `n` leading blanks (space or no-break space) of a box row.
// оригинал: `hub/ui/terminal.rs:325`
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
// оригинал: `hub/ui/terminal.rs:333`
pub fn input_box_rows<R: ScreenRow>(rows: &[R]) -> Option<(usize, usize)> {
    let bottom = rows.iter().rposition(|l| is_border(l.text()))?;
    for i in (0..bottom).rev() {
        if rows[i].text().trim_start().starts_with(PROMPT) {
            return Some((i, bottom));
        }
        if is_border(rows[i].text()) {
            return None;
        }
    }
    None
}

/// The input box on screen: (first row, last row with text, typed text). `None` when no box is on screen.
/// Mirrors draft_from_rows in copy-input.py.
// оригинал: `hub/ui/terminal.rs:343`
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
}

impl FromIterator<(char, usize, usize)> for LaidRow {
    fn from_iter<I: IntoIterator<Item = (char, usize, usize)>>(iter: I) -> Self {
        let cells: Vec<(char, usize, usize)> = iter.into_iter().collect();
        Self { text: cells.iter().map(|&(c, ..)| c).collect(), cells }
    }
}

impl ScreenRow for LaidRow {
    fn text(&self) -> &str {
        &self.text
    }
    fn cells(&self) -> Vec<(char, usize, usize)> {
        self.cells.clone()
    }
}

/// Display width of a character in terminal cells: 0 for combining marks and joiners (they belong to the
/// character before them), 2 for East Asian wide and emoji, else 1. Enough for what gets typed in a prompt.
/// Only for rows that come as bare text; the terminal's rows carry the core's widths (`LaidRow`).
// оригинал: `hub/ui/terminal.rs:502`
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
// оригинал: `hub/ui/terminal.rs:515`
pub struct BoxRow {
    pub cells: Vec<(char, usize)>,
    pub text_end: usize,
    /// The cells each of `cells` takes, as the row was laid out.
    widths: Vec<usize>,
}

// оригинал: `hub/ui/terminal.rs:516`
pub fn is_blank(c: char) -> bool {
    c == ' ' || c == '\u{a0}'
}

// оригинал: `hub/ui/terminal.rs:517`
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
    BoxRow { text_end: body.last().map_or(start, |(_, end)| *end), cells: body.to_vec(), widths: widths[skip..skip + body.len()].to_vec() }
}

impl BoxRow {
    /// Column where the first character starts.
    // оригинал: `hub/ui/terminal.rs:541`
    pub fn first_start(&self) -> usize {
        self.start(0)
    }
    /// Column where character `k` starts; the end of the text past the last one.
    pub fn start(&self, k: usize) -> usize {
        self.cells.get(k).map_or(self.text_end, |(_, end)| end - self.widths[k])
    }
    /// Cells of the last word of the row (the characters after its last blank).
    // оригинал: `hub/ui/terminal.rs:543`
    pub fn tail_width(&self) -> usize {
        match self.cells.iter().rposition(|(c, _)| is_blank(*c)) {
            Some(i) => self.text_end - self.cells[i].1,
            None => self.text_end - self.first_start(),
        }
    }
    /// Cells of the first word of the row (the characters up to its first blank).
    // оригинал: `hub/ui/terminal.rs:550`
    pub fn head_width(&self) -> usize {
        match self.cells.iter().take_while(|(c, _)| !is_blank(*c)).last() {
            Some((_, end)) => end - self.first_start(),
            None => 0,
        }
    }
}

/// Characters of the draft before the cell column `col` of a row: the typed characters ending at or before it, then
/// up to `virtual_blanks` trailing blanks the caret stands behind (they are not shown on screen).
// оригинал: `hub/ui/terminal.rs:560`
pub fn char_index(row: &BoxRow, col: usize, virtual_blanks: usize) -> usize {
    if col <= row.text_end {
        row.cells.iter().filter(|(_, e)| *e <= col).count()
    } else {
        row.cells.len() + (col - row.text_end).min(virtual_blanks)
    }
}

/// Characters of the draft between the end of `row` and the start of `next`: 1 for a newline or a word wrap
/// (the blank it swallowed), 0 when the wrap split a word. The reasoning is in the doc of `caret_steps`.
// оригинал: `hub/ui/terminal.rs:566`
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
// оригинал: `hub/ui/terminal.rs:589`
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
// оригинал: `hub/ui/terminal.rs:672`
pub fn looks_like_menu<R: ScreenRow>(rows: &[R], prompt: usize) -> bool {
    if prompt.checked_sub(1).is_some_and(|above| is_border(rows[above].text())) {
        return false;
    }
    let after = rows[prompt].text().trim_start()[PROMPT.len_utf8()..].trim_start_matches([' ', '\u{a0}']);
    let digits = after.chars().take_while(|c| c.is_ascii_digit()).count();
    digits > 0 && after[digits..].starts_with(['.', ')'])
}

/// Where a mouse selection sits in the typed text of the input box, as draft-character offsets. VTE exposes only
/// the selected text, not its coordinates, so the place comes from `anchor` — the screen cell of the button press
/// that made the selection — and the text is then matched against the typed rows around it. A selection whose press
/// is unknown or lies outside the typed rows (the output above the box, the status line below it) is not in the box,
/// whatever its text: the same word standing once in the draft proves nothing. `selected` is
/// `text_selected`: lines split on `\n`, trailing blanks of every line and a trailing empty line dropped, the
/// indent of the lines after the first (they start at column 0 of a continuation row) dropped too. A line must equal
/// the cells of a row (first line: the row's tail from some character, a single line: any run inside a row; middle
/// lines: whole rows; last line: the start of its row).
///
/// Returns `(start, end, end_cell)`: the offsets are counted like `caret_steps` counts (characters of the draft,
/// plus `join_chars` between rows), `end_cell` is `(screen row, column just after the last selected character)`,
/// the target to move the caret to. `None` when no occurrence of the text in the typed rows begins or ends under
/// the press, when two do and the press cannot tell which, or when the text is empty: the selection is then not
/// ours to edit.
// оригинал: `hub/ui/terminal.rs:798`
pub fn selection_in_box<R: ScreenRow>(rows: &[R], box_rows: (usize, usize), anchor: Option<(usize, usize)>, selected: &str, cols: usize) -> Option<(usize, usize, (usize, usize))> {
    let (first, end) = box_rows;
    if end > rows.len() || first >= end {
        return None;
    }
    let parsed: Vec<BoxRow> = (first..end).map(|r| parse_box_row(&rows[r], r == first)).collect();
    let last_text = parsed.iter().rposition(|r| !r.cells.is_empty())?;
    let mut lines: Vec<Vec<char>> = selected
        .split('\n')
        .enumerate()
        .map(|(i, l)| strip_indent(l.trim_end_matches(is_blank), if i == 0 { 0 } else { 2 }).chars().collect())
        .collect();
    if lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return None;
    }
    let text = |r: usize| -> Vec<char> { parsed[r].cells.iter().map(|(c, _)| *c).collect() };
    let m = lines.len();
    // candidates: (row, first char index, last row, end char index in the last row)
    let mut found: Vec<(usize, usize, usize, usize)> = Vec::new();
    for r in 0..=last_text {
        let row = text(r);
        if m == 1 {
            let n = lines[0].len();
            found.extend((0..=row.len().saturating_sub(n)).filter(|&k| k + n <= row.len() && row[k..k + n] == lines[0][..]).map(|k| (r, k, r, k + n)));
        } else if r + m - 1 <= last_text {
            let start_ok = |k: usize| row[k..] == lines[0][..];
            let rest_ok = (1..m - 1).all(|i| text(r + i) == lines[i]) && text(r + m - 1).starts_with(&lines[m - 1]);
            if rest_ok {
                found.extend((0..=row.len()).filter(|&k| start_ok(k)).map(|k| (r, k, r + m - 1, lines[m - 1].len())));
            }
        }
    }
    // the cell where character `k` of row `r` begins / where the characters before `k` end
    let begin_col = |r: usize, k: usize| parsed[r].start(k);
    let end_col = |r: usize, k: usize| if k == 0 { parsed[r].first_start() } else { parsed[r].cells[k - 1].1 };
    let (arow, acol) = anchor?;
    let a = (arow.checked_sub(first)?, acol);
    // the press began at the first or (dragging backwards) the last selected character, give or take one cell
    let first_span = |c: &(usize, usize, usize, usize)| a.0 == c.0 && (begin_col(c.0, c.1)..=end_col(c.0, if m == 1 { c.3 } else { parsed[c.0].cells.len() })).contains(&a.1);
    let last_span = |c: &(usize, usize, usize, usize)| a.0 == c.2 && (begin_col(c.2, if m == 1 { c.1 } else { 0 })..=end_col(c.2, c.3)).contains(&a.1);
    let hits: Vec<_> = found.iter().filter(|c| first_span(c) || last_span(c)).copied().collect();
    // overlapping occurrences ("aa" in "aaaa"): the one that begins or ends exactly under the press
    let exact: Vec<_> = hits.iter().filter(|c| (a.0 == c.0 && a.1 == begin_col(c.0, c.1)) || (a.0 == c.2 && a.1 + 1 == end_col(c.2, c.3))).copied().collect();
    let (r, k, r_end, k_end) = match (hits.len(), exact.len()) {
        (1, _) => hits.first().copied(),
        (_, 1) => exact.first().copied(),
        _ => None,
    }?;
    let offset = |row: usize, k: usize| (0..row).map(|i| parsed[i].cells.len() + join_chars(&parsed[i], &parsed[i + 1], cols)).sum::<usize>() + k;
    let (start, stop) = (offset(r, k), offset(r_end, k_end));
    (stop > start).then(|| (start, stop, (first + r_end, end_col(r_end, k_end))))
}

/// A plain click on a typed row of the input box → the arrow bytes that carry Claude Code's caret there.
/// `rows` are the visible screen rows top to bottom, `caret` the terminal cursor cell (`None` when scrolled out of
/// view), `click` the clicked cell `(row, column)`. `None` — nothing is sent: no box, a menu, caret out of view, the
/// click not on typed text, no move needed, or more than `MAX_ARROWS` presses.
// оригинал: `hub/ui/terminal.rs:769` (move_caret_to_click)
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

/// Backspace / Delete / a printable key with a mouse selection standing: when the selection lies inside the typed
/// text of the input box, the bytes that delete it there — arrows to the selection's end, then one `DEL` per selected
/// character. `anchor` is the press cell as a screen cell of the view as it is now (`None` when unknown or scrolled
/// out of sight), `selected` the selected text. `None` — nothing is sent and the key behaves as usual.
// оригинал: `hub/ui/terminal.rs:847` (delete_selection_in_box)
pub fn delete_selection<R: ScreenRow>(rows: &[R], cols: usize, caret: Option<(usize, usize)>, anchor: Option<(usize, usize)>, selected: &str) -> Option<Vec<u8>> {
    let box_rows = input_box_rows(rows)?;
    if looks_like_menu(rows, box_rows.0) {
        return None;
    }
    let caret = caret?;
    let (start, end, end_cell) = selection_in_box(rows, box_rows, anchor, selected, cols)?;
    let steps = caret_steps(rows, box_rows, caret, end_cell, cols)?;
    let count = steps.unsigned_abs() as usize;
    if count > MAX_ARROWS || end - start > MAX_ARROWS {
        return None;
    }
    let mut keys = if steps < 0 { ARROW_LEFT } else { ARROW_RIGHT }.repeat(count);
    keys.push_str(&DEL.repeat(end - start));
    Some(keys.into_bytes())
}

/// What Ctrl+Shift+A does.
// оригинал: `hub/ui/terminal.rs:303` (select_input_box)
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectBox {
    /// No box on screen: send Ctrl+A (`\x01`) to the session.
    SendCtrlA,
    /// The box is empty: tell the owner so.
    Empty,
    /// Highlight these screen rows (inclusive); `draft` is the typed text.
    Rows { first: usize, last: usize, draft: String },
}

// оригинал: `hub/ui/terminal.rs:303` (select_input_box)
pub fn select_box<R: ScreenRow>(rows: &[R]) -> SelectBox {
    match draft_from_rows(rows) {
        None => SelectBox::SendCtrlA,
        Some((_, _, draft)) if draft.is_empty() => SelectBox::Empty,
        Some((first, last, draft)) => SelectBox::Rows { first, last, draft },
    }
}

/// `true` while Claude Code shows its own input box (not a menu or a permission dialog) — the condition for pasting
/// text into it. `rows` must be the bottom of the content, so a view scrolled up into the history does not hide it.
// оригинал: `hub/ui/terminal.rs:609` (input_box_on_screen)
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
    #[test]
    fn box_rows_are_prompt_and_bottom_border() {
        let (_, b) = screen(&["\u{276F} abc", "  def"]);
        assert_eq!(b, (3, 5));
        assert_eq!(input_box_rows(&rows("just a shell $ ")), None);
    }

    // ---- selection in the input box: where a selected text sits in the draft ----
    fn sel(box_lines: &[&str], anchor: Option<(usize, usize)>, selected: &str, cols: usize) -> Option<(usize, usize, (usize, usize))> {
        let (rows, b) = screen(box_lines);
        selection_in_box(&rows, b, anchor.map(|(r, c)| (3 + r, c)), selected, cols)
    }
    #[test]
    fn selection_single_line_offsets_and_end_cell() {
        // "hello world": text from column 2; "lo wo" = characters 3..8, ends after the o of "world" (column 10)
        assert_eq!(sel(&["\u{276F} hello world"], Some((0, 5)), "lo wo", 80), Some((3, 8, (3, 10))));
        // trailing blanks of the selection do not matter
        assert_eq!(sel(&["\u{276F} hello world"], Some((0, 5)), "lo wo  ", 80), Some((3, 8, (3, 10))));
    }
    #[test]
    fn selection_across_a_newline_counts_it() {
        // c, newline, d, e = characters 2..6; the end is after the e (row 1, column 4)
        assert_eq!(sel(&["\u{276F} abc", "  def"], Some((0, 4)), "c\nde", 80), Some((2, 6, (4, 4))));
        // a selection that began at column 0 of the continuation row carries its indent
        assert_eq!(sel(&["\u{276F} abc", "  def"], Some((1, 3)), "c\n  de", 80), Some((2, 6, (4, 4))));
    }
    #[test]
    fn selection_repeated_word_is_settled_by_the_anchor() {
        // "aa aa": the second aa begins at column 5
        assert_eq!(sel(&["\u{276F} aa aa"], Some((0, 5)), "aa", 80), Some((3, 5, (3, 7))));
        assert_eq!(sel(&["\u{276F} aa aa"], Some((0, 2)), "aa", 80), Some((0, 2, (3, 4))));
        // dragged backwards: the press is at the last character
        assert_eq!(sel(&["\u{276F} aa aa"], Some((0, 6)), "aa", 80), Some((3, 5, (3, 7))));
        // overlapping occurrences: the press at the first cell can only begin the first one ...
        assert_eq!(sel(&["\u{276F} aaaa"], Some((0, 2)), "aa", 80), Some((0, 2, (3, 4))));
        // ... and in the middle it could be a forward drag from one or a backward drag to another: not ours
        assert_eq!(sel(&["\u{276F} aaaa"], Some((0, 3)), "aa", 80), None);
    }
    #[test]
    fn selection_not_ours_is_none() {
        assert_eq!(sel(&["\u{276F} aa aa"], Some((0, 40)), "aa", 80), None); // anchor away from both
        assert_eq!(sel(&["\u{276F} aa aa"], Some((0, 2)), "zzz", 80), None);
        assert_eq!(sel(&["\u{276F} aa aa"], Some((0, 2)), "", 80), None);
        assert_eq!(sel(&["\u{276F} aa aa"], Some((0, 2)), "  \n", 80), None);
        assert_eq!(sel(&["\u{276F} abc", "  def"], Some((0, 4)), "c\nxe", 80), None);
    }
    #[test]
    fn selection_made_outside_the_typed_text_is_never_ours() {
        // the word stands once in the draft and was selected somewhere else: the draft keeps it
        let (rows, b) = screen(&["\u{276F} hello world", "  again"]);
        for row in 0..b.0 {
            assert_eq!(selection_in_box(&rows, b, Some((row, 2)), "world", 80), None, "press in the output, row {row}");
        }
        for row in b.1..rows.len() + 2 {
            assert_eq!(selection_in_box(&rows, b, Some((row, 2)), "world", 80), None, "press below the box, row {row}");
        }
        // a selection nobody saw being made (no press, or a press scrolled out of sight)
        assert_eq!(selection_in_box(&rows, b, None, "world", 80), None);
        // the same press inside the word is ours
        assert_eq!(selection_in_box(&rows, b, Some((b.0, 9)), "world", 80), Some((6, 11, (b.0, 13))));
    }
    #[test]
    fn selection_across_a_split_word_adds_no_join() {
        // 20 columns (rows hold 16): the wrap split the 20-letter word, so o p | q r are four neighbours
        assert_eq!(sel(&["\u{276F} abcdefghijklmnop", "  qrst"], Some((0, 16)), "op\nqr", 20), Some((14, 18, (4, 4))));
        // and a wrap that swallowed a blank counts it
        assert_eq!(sel(&["\u{276F} aaaa bbbb cc ddd", "  eee fff"], Some((0, 15)), "ddd\neee", 20), Some((13, 20, (4, 5))));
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
        // "lo wo" ends at column 10, the caret stands after the d (column 13): 3 Left, 5 DEL
        assert_eq!(delete_selection(&r, 80, Some((3, 13)), Some((3, 5)), "lo wo"), Some(keys(3, 0, 5)));
        // caret already at the selection's end: only DEL
        let (r, _) = screen(&["\u{276F} aa aa"]);
        assert_eq!(delete_selection(&r, 80, Some((3, 7)), Some((3, 5)), "aa"), Some(keys(0, 0, 2)));
    }
    #[test]
    fn delete_selection_leaves_the_key_alone() {
        let (r, _) = screen(&["\u{276F} aa aa"]);
        assert_eq!(delete_selection(&r, 80, Some((3, 7)), None, "aa"), None); // press unknown
        assert_eq!(delete_selection(&r, 80, None, Some((3, 5)), "aa"), None); // caret out of view
        assert_eq!(delete_selection(&r, 80, Some((3, 7)), Some((3, 5)), "zzz"), None); // text not in the draft
        let q = question();
        assert_eq!(delete_selection(&q, 80, Some((5, 5)), Some((5, 3)), "Red"), None); // a question is up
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
