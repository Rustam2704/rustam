//! The Markdown of Claude Code's messages as the Chat panel and the reader show it: one parser (`parse`) and one styling
//! (`spans`). The text shown keeps, for each of its bytes, the bytes of the message it came from (`Doc::source_range`), so a
//! selection of the text shown copies the message as it was written, markers and all.
//!
//! What is read: ATX headings, fenced code (an unclosed fence runs to the end: a folded message is cut anywhere), bullet and
//! numbered lists (nesting kept as indentation), block quotes, pipe tables, horizontal rules; inside a line strong, em, both,
//! code spans, links, bare web addresses and backslash escapes. An unclosed marker is plain text. No HTML.
use std::ops::Range;
use std::sync::Arc;
use rustam_tree::{Color, Span};

/// How a run of the text shown is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) struct Style {
    pub strong: bool,
    pub em: bool,
    /// Inline code.
    pub code: bool,
    /// A line of a fenced code block (or the new line between two of them).
    pub block: bool,
    /// 1..=6 for a heading's words, 0 elsewhere.
    pub heading: u8,
    pub link: bool,
    /// A list's marker, a quote's bar, a rule, a table's lines.
    pub marker: bool,
    pub table: bool,
}

/// A piece of the text shown and the bytes of the source it came from: copied as it is (`verbatim`, byte for byte), or put
/// in place of its source (a list's `• `, a table's padding, a marker that shows nothing).
#[derive(Clone, Debug)]
struct Seg { out: Range<usize>, src: Range<usize>, verbatim: bool }

/// A message's Markdown, rendered.
#[derive(Clone, Debug, Default)]
pub(in crate::ui) struct Doc {
    text: String,
    /// The runs of `text` by style, in order, covering all of it.
    runs: Vec<(Range<usize>, Style)>,
    /// The pieces of `text` in order (and so in the source's order), covering all of the source.
    segs: Vec<Seg>,
    /// The code blocks' ranges of `text`.
    blocks: Vec<Range<usize>>,
    /// The links' ranges of `text` and their addresses.
    links: Vec<(Range<usize>, String)>,
    /// The source's bytes before the first cell and after the last cell of each table row (the outer pipes and the blanks by
    /// them), in order: a copy that begins or ends in one leaves it out.
    lead: Vec<Range<usize>>,
    trail: Vec<Range<usize>>,
    src_len: usize,
}

/// A rule's width, characters.
const RULE: usize = 24;

impl Doc {
    pub(in crate::ui) fn text(&self) -> &str { &self.text }
    pub(in crate::ui) fn into_text(self) -> String { self.text }
    pub(in crate::ui) fn runs(&self) -> &[(Range<usize>, Style)] { &self.runs }
    /// The code blocks' byte ranges of the text shown.
    pub(in crate::ui) fn code_blocks(&self) -> &[Range<usize>] { &self.blocks }
    /// The inline code's byte ranges of the text shown.
    pub(in crate::ui) fn inline_code(&self) -> Vec<Range<usize>> { self.runs.iter().filter(|(_, s)| s.code && !s.block).map(|(r, _)| r.clone()).collect() }
    /// The links' byte ranges of the text shown, with their addresses.
    pub(in crate::ui) fn links(&self) -> &[(Range<usize>, String)] { &self.links }
    /// The address of the link at the byte `at` of the text shown (its end included: a place found under the pointer is the
    /// boundary nearest to it).
    pub(in crate::ui) fn link_at(&self, at: usize) -> Option<&str> { self.links().iter().find(|(r, _)| r.start <= at && at <= r.end).map(|(_, url)| url.as_str()) }
    /// The bytes of the source the bytes `from..to` of the text shown came from: a start goes to the smallest source byte
    /// that shows there, an end to the largest (a selection of `bold` copies `**bold**`, of the whole text the whole
    /// source). A table row is copied as its cells with the `|` between them, not the outer pipes: a copy that begins in the
    /// blanks and the pipe before a row's first cell begins at the cell, one that ends after its last cell ends there. The rows
    /// between the ends of a copy keep their pipes.
    pub(in crate::ui) fn source_range(&self, from: usize, to: usize) -> Range<usize> {
        let (from, to) = (from.min(to), from.max(to));
        let mut r = self.source_at(from, true)..self.source_at(to, false);
        if r.start < r.end {
            if let Some(lead) = self.lead.iter().find(|l| l.start <= r.start && r.start < l.end) { r.start = lead.end.min(r.end); }
            if let Some(trail) = self.trail.iter().find(|t| t.start < r.end && r.end <= t.end) { r.end = trail.start.max(r.start); }
        }
        r
    }
    fn source_at(&self, p: usize, start: bool) -> usize {
        let first = self.segs.partition_point(|s| s.out.end < p);
        let mut best: Option<usize> = None;
        for s in &self.segs[first..] {
            if s.out.start > p { break; }
            let v = if s.verbatim { s.src.start + (p - s.out.start) }
                else if s.out.is_empty() || (p > s.out.start && p < s.out.end) { if start { s.src.start } else { s.src.end } }
                else if p == s.out.start { s.src.start } else { s.src.end };
            best = Some(best.map_or(v, |b| if start { b.min(v) } else { b.max(v) }));
        }
        best.unwrap_or(if start { 0 } else { self.src_len })
    }

    fn style_run(&mut self, from: usize, style: Style) {
        let to = self.text.len();
        if to == from { return; }
        if let Some((r, s)) = self.runs.last_mut() && *s == style && r.end == from { r.end = to; return; }
        self.runs.push((from..to, style));
    }
    fn seg(&mut self, out: Range<usize>, src: Range<usize>, verbatim: bool) {
        if out.is_empty() && src.is_empty() { return; }
        if let Some(last) = self.segs.last_mut() && last.verbatim == verbatim && last.out.end == out.start && last.src.end == src.start && (verbatim || (last.out.is_empty() && out.is_empty())) {
            last.out.end = out.end;
            last.src.end = src.end;
            return;
        }
        self.segs.push(Seg { out, src, verbatim });
    }
    /// The source's bytes `r` shown as they are.
    fn copy(&mut self, src: &str, r: Range<usize>, style: Style) {
        let from = self.text.len();
        self.text.push_str(&src[r.clone()]);
        self.seg(from..self.text.len(), r, true);
        self.style_run(from, style);
    }
    /// `text` shown in place of the source's bytes `r`.
    fn put(&mut self, text: &str, r: Range<usize>, style: Style) {
        let from = self.text.len();
        self.text.push_str(text);
        self.seg(from..self.text.len(), r, false);
        self.style_run(from, style);
    }
    /// The source's bytes `r` show nothing.
    fn skip(&mut self, r: Range<usize>) {
        let at = self.text.len();
        self.seg(at..at, r, false);
    }
    /// The new line before a line shown: none before the first.
    fn line_sep(&mut self, sep: Range<usize>, style: Style) {
        if sep.is_empty() { return; }
        if self.text.is_empty() { self.skip(sep) } else { self.put("\n", sep, style) }
    }
}

/// The base style of a message's body: what plain text is drawn with.
pub(in crate::ui) struct Base { pub size: f32, pub color: Color, pub family: Option<Arc<str>>, pub italic: bool }

/// The spans of the text shown in `base`: strong is bold, em italic, a heading bold and larger, code and tables monospace and a
/// little smaller, links in the accent colour, markers muted. An empty text is one empty span.
pub(in crate::ui) fn spans(doc: &Doc, base: &Base) -> Vec<Span> {
    let mono: Arc<str> = Arc::from("monospace");
    let mut out: Vec<Span> = doc.runs().iter().map(|(r, s)| {
        let code = s.code || s.block || s.table;
        let size = base.size * match s.heading { 1 => 1.25, 2 => 1.15, _ => 1.0 } * if code { 0.95 } else { 1.0 };
        let color = if s.link { rustam_style::Role::Accent.color() } else if s.marker { rustam_style::Role::TextMuted.color() } else { base.color };
        Span { text: doc.text[r.clone()].to_owned(), color, size, weight: if s.strong || s.heading > 0 { 700 } else { 400 }, italic: base.italic || s.em, image: None,
            family: if code { Some(mono.clone()) } else { base.family.clone() } }
    }).collect();
    if out.is_empty() { out.push(Span { text: String::new(), color: base.color, size: base.size, weight: 400, italic: base.italic, image: None, family: base.family.clone() }); }
    out
}

/// What a copy of the bytes `from..to` of a text made of `label` and the rendered `doc` gives: the label's part as shown, the
/// rest as the `source` the doc was rendered from.
pub(in crate::ui) fn copy_with_label(label: &str, doc: &Doc, source: &str, from: usize, to: usize) -> String {
    let (from, to) = (from.min(to), from.max(to));
    let mut out = String::new();
    if from < label.len() { out.push_str(label.get(from..to.min(label.len())).unwrap_or_default()); }
    if to > label.len() {
        let r = doc.source_range(from.max(label.len()) - label.len(), to - label.len());
        out.push_str(source.get(r).unwrap_or_default());
    }
    out
}

/// A line of the source: the new line before it (empty for the first) and its words (without the new line, and without a
/// `\r` before it).
struct Line { sep: Range<usize>, body: Range<usize> }
fn lines(src: &str) -> Vec<Line> {
    let mut out = Vec::new();
    let (mut start, mut sep) = (0, 0..0);
    loop {
        let end = src[start..].find('\n').map_or(src.len(), |n| start + n);
        let body_end = if end < src.len() && end > start && src.as_bytes()[end - 1] == b'\r' { end - 1 } else { end };
        out.push(Line { sep: sep.clone(), body: start..body_end });
        if end == src.len() { break; }
        sep = body_end..end + 1;
        start = end + 1;
    }
    out
}

/// The Markdown of `src`, rendered.
pub(in crate::ui) fn parse(src: &str) -> Doc {
    let mut doc = Doc { src_len: src.len(), ..Doc::default() };
    let lines = lines(src);
    let mut i = 0;
    while i < lines.len() {
        let body = lines[i].body.clone();
        if let Some((ch, n)) = fence_open(&src[body.clone()]) {
            doc.skip(lines[i].sep.start..body.end);
            i += 1;
            let code = Style { block: true, ..Style::default() };
            let mut range: Option<Range<usize>> = None;
            while i < lines.len() {
                let line = &lines[i];
                i += 1;
                if fence_closes(&src[line.body.clone()], ch, n) { doc.skip(line.sep.start..line.body.end); break; }
                doc.line_sep(line.sep.clone(), code);
                let from = doc.text.len();
                doc.copy(src, line.body.clone(), code);
                range.get_or_insert(from..from).end = doc.text.len();
            }
            if let Some(r) = range { doc.blocks.push(r); }
            continue;
        }
        if let Some(rows) = table_rows(src, &lines[i..]) {
            table(&mut doc, src, &lines[i..i + rows]);
            i += rows;
            continue;
        }
        doc.line_sep(lines[i].sep.clone(), Style::default());
        line(&mut doc, src, body);
        i += 1;
    }
    doc
}

/// A fence that opens a code block: its character and length.
fn fence_open(line: &str) -> Option<(u8, usize)> {
    let t = line.trim_start();
    let ch = *t.as_bytes().first().filter(|c| matches!(c, b'`' | b'~'))?;
    let n = t.bytes().take_while(|&c| c == ch).count();
    (n >= 3 && !(ch == b'`' && t[n..].contains('`'))).then_some((ch, n))
}
fn fence_closes(line: &str, ch: u8, n: usize) -> bool {
    let t = line.trim();
    t.len() >= n && t.bytes().all(|c| c == ch)
}
fn rule(t: &str) -> bool {
    let Some(c) = t.chars().next().filter(|c| matches!(c, '-' | '*' | '_')) else { return false };
    t.chars().all(|x| x == c || x == ' ' || x == '\t') && t.chars().filter(|&x| x == c).count() >= 3
}

/// One line that is no code and no table.
fn line(doc: &mut Doc, src: &str, r: Range<usize>) {
    let b = src.as_bytes();
    let text = &src[r.clone()];
    let t = text.trim_start();
    let lead = text.len() - t.len();
    let body = r.start + lead;
    let plain = Style::default();
    let marker = Style { marker: true, ..plain };
    if t.is_empty() { doc.copy(src, r, plain); return; }
    let hashes = t.bytes().take_while(|&c| c == b'#').count();
    if lead <= 3 && (1..=6).contains(&hashes) && t.as_bytes().get(hashes).is_none_or(|c| matches!(c, b' ' | b'\t')) {
        let mut a = body + hashes;
        while a < r.end && matches!(b[a], b' ' | b'\t') { a += 1; }
        let mut z = r.end;
        while z > a && b[z - 1].is_ascii_whitespace() { z -= 1; }
        // A closing run of `#` after a blank is not the heading's words.
        let mut y = z;
        while y > a && b[y - 1] == b'#' { y -= 1; }
        if y < z && (y == a || matches!(b[y - 1], b' ' | b'\t')) {
            z = y;
            while z > a && b[z - 1].is_ascii_whitespace() { z -= 1; }
        }
        doc.skip(r.start..a);
        inline(doc, src, a..z, Style { heading: hashes as u8, ..plain });
        doc.skip(z..r.end);
        return;
    }
    if rule(t.trim_end()) { doc.put(&"─".repeat(RULE), r, marker); return; }
    if t.starts_with('>') {
        doc.copy(src, r.start..body, plain);
        let mut a = body;
        while a < r.end && b[a] == b'>' {
            let e = if a + 1 < r.end && b[a + 1] == b' ' { a + 2 } else { a + 1 };
            doc.put("│ ", a..e, marker);
            a = e;
        }
        line(doc, src, a..r.end);
        return;
    }
    let bullet = matches!(t.as_bytes(), [b'-' | b'*' | b'+', b' ' | b'\t', ..]);
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    let ordered = (1..=9).contains(&digits) && matches!(t.as_bytes().get(digits..digits + 2), Some([b'.' | b')', b' ' | b'\t']));
    if bullet {
        doc.copy(src, r.start..body, plain);
        doc.put("• ", body..body + 2, marker);
        inline(doc, src, body + 2..r.end, plain);
        return;
    }
    if ordered {
        doc.copy(src, r.start..body, plain);
        doc.copy(src, body..body + digits + 2, marker);
        inline(doc, src, body + digits + 2..r.end, plain);
        return;
    }
    inline(doc, src, r, plain);
}

/// The cells of a table's row: their words' ranges, without the pipes and the blanks around them.
fn cells(src: &str, r: Range<usize>) -> Vec<Range<usize>> {
    let b = src.as_bytes();
    let trim = |mut a: usize, mut z: usize| {
        while a < z && b[a].is_ascii_whitespace() { a += 1; }
        while z > a && b[z - 1].is_ascii_whitespace() { z -= 1; }
        a..z
    };
    let Range { start: mut a, end: mut z } = trim(r.start, r.end);
    if a < z && b[a] == b'|' { a += 1; }
    if z > a && b[z - 1] == b'|' && b[z - 2] != b'\\' { z -= 1; }
    let mut out = Vec::new();
    let mut start = a;
    for j in a..=z {
        if j == z || (b[j] == b'|' && b[j - 1] != b'\\') {
            out.push(trim(start, j));
            start = j + 1;
        }
    }
    out
}
fn is_delim(src: &str, r: Range<usize>) -> bool {
    src[r.clone()].contains('|') && cells(src, r).iter().all(|c| {
        let t = &src[c.clone()];
        let t = t.strip_prefix(':').unwrap_or(t);
        let t = t.strip_suffix(':').unwrap_or(t);
        !t.is_empty() && t.bytes().all(|x| x == b'-')
    })
}
/// How many lines a table starting at the first of `lines` takes: its header, its `|---|` row and its rows.
fn table_rows(src: &str, lines: &[Line]) -> Option<usize> {
    let [head, delim, ..] = lines else { return None };
    if !src[head.body.clone()].contains('|') || !is_delim(src, delim.body.clone()) { return None; }
    Some(2 + lines[2..].iter().take_while(|l| { let t = src[l.body.clone()].trim(); !t.is_empty() && t.contains('|') }).count())
}
/// A table as monospace rows, its columns padded to one width, ` │ ` between them, the `|---|` row a line of `─`.
fn table(doc: &mut Doc, src: &str, lines: &[Line]) {
    let rows: Vec<Option<Vec<Range<usize>>>> = lines.iter().enumerate().map(|(k, l)| (k != 1).then(|| cells(src, l.body.clone()))).collect();
    let body = Style { table: true, ..Style::default() };
    let head = Style { strong: true, ..body };
    let bar = Style { marker: true, ..body };
    let width_of = |r: &Range<usize>| { let mut scratch = Doc::default(); inline(&mut scratch, src, r.clone(), body); scratch.text.chars().count() };
    let cols = rows.iter().flatten().map(Vec::len).max().unwrap_or(0);
    let mut widths = vec![0; cols];
    for row in rows.iter().flatten() { for (c, cell) in row.iter().enumerate() { widths[c] = widths[c].max(width_of(cell)); } }
    let total = widths.iter().sum::<usize>() + 3 * cols.saturating_sub(1);
    for (k, line) in lines.iter().enumerate() {
        doc.line_sep(line.sep.clone(), body);
        // What stands outside the cells of the row in the source (the outer pipes and the blanks by them).
        let edge = cells(src, line.body.clone());
        if let (Some(first), Some(last)) = (edge.first(), edge.last()) {
            if line.body.start < first.start { doc.lead.push(line.body.start..first.start); }
            if last.end < line.body.end { doc.trail.push(last.end..line.body.end); }
        }
        let Some(row) = &rows[k] else { doc.put(&"─".repeat(total.max(3)), line.body.clone(), bar); continue };
        let style = if k == 0 { head } else { body };
        doc.skip(line.body.start..row[0].start);
        for (c, cell) in row.iter().enumerate() {
            let from = doc.text.len();
            inline(doc, src, cell.clone(), style);
            let shown = doc.text[from..].chars().count();
            match row.get(c + 1) {
                Some(next) => doc.put(&format!("{} │ ", " ".repeat(widths[c].saturating_sub(shown))), cell.end..next.start, bar),
                None => doc.skip(cell.end..line.body.end),
            }
        }
    }
}

/// Markup found inside a line.
enum Mark { Escape, Code { n: usize, close: usize }, Emph { n: usize, close: usize }, Link { text_end: usize, end: usize, url: String }, Auto { end: usize } }

fn run(b: &[u8], i: usize, end: usize, c: u8) -> usize { b[i..end].iter().take_while(|&&x| x == c).count() }
/// The closing run of exactly `n` backticks from `from`.
fn ticks_close(b: &[u8], from: usize, end: usize, n: usize) -> Option<usize> {
    let mut j = from;
    while j < end {
        if b[j] == b'`' { let m = run(b, j, end, b'`'); if m == n { return Some(j); } j += m; } else { j += 1; }
    }
    None
}
/// The closing run of exactly `n` of `c` from `from`: after a non-blank, not inside a code span, for `_` not before a
/// letter.
fn emph_close(src: &str, from: usize, end: usize, c: u8, n: usize) -> Option<usize> {
    let b = src.as_bytes();
    let mut j = from;
    while j < end {
        match b[j] {
            b'\\' => j += 2,
            b'`' => { let m = run(b, j, end, b'`'); j = ticks_close(b, j + m, end, m).map_or(j + m, |k| k + m); }
            x if x == c => {
                let m = run(b, j, end, c);
                let before = src[..j].chars().next_back();
                let after = src[j + m..].chars().next();
                if m == n && j > from && before.is_some_and(|ch| !ch.is_whitespace()) && (c == b'*' || !after.is_some_and(char::is_alphanumeric)) { return Some(j); }
                j += m;
            }
            _ => j += 1,
        }
    }
    None
}
/// A link `[text](url)` at `i`: where its text ends, where it ends, its address.
fn link(src: &str, i: usize, end: usize) -> Option<(usize, usize, String)> {
    let b = src.as_bytes();
    let (mut j, mut depth) = (i + 1, 0);
    while j < end {
        match b[j] { b'\\' => j += 1, b'[' => depth += 1, b']' if depth == 0 => break, b']' => depth -= 1, _ => {} }
        j += 1;
    }
    if j + 1 >= end || j == i + 1 || b[j + 1] != b'(' { return None; }
    let (mut k, mut depth) = (j + 2, 0);
    while k < end {
        match b[k] { b'(' => depth += 1, b')' if depth == 0 => break, b')' => depth -= 1, _ => {} }
        k += 1;
    }
    if k >= end { return None; }
    let url = src[j + 2..k].split_whitespace().next().unwrap_or("").trim_matches(|c| c == '<' || c == '>');
    (!url.is_empty()).then(|| (j, k + 1, url.to_owned()))
}
/// The end of a bare web address at `i`: up to a blank, without the punctuation after it.
fn url_end(src: &str, i: usize, end: usize) -> usize {
    let s = &src[i..end];
    let mut z = s.find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '`' | '"')).unwrap_or(s.len());
    while let Some(last) = s[..z].chars().next_back() {
        let t = &s[..z];
        let trim = matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' | '_' | '~') || (last == ')' && t.matches('(').count() < t.matches(')').count());
        if !trim { break; }
        z -= last.len_utf8();
    }
    i + z
}
/// The markup at the byte `i` of a line ending at `end`; `Err(n)`: none, the next `n` bytes are plain text.
fn detect(src: &str, i: usize, end: usize, style: Style) -> Result<Mark, usize> {
    let b = src.as_bytes();
    // Read only at an ASCII byte (a boundary of characters): `i` steps over the bytes of a character one by one.
    let before = || src[..i].chars().next_back();
    match b[i] {
        b'\\' if i + 1 < end && b[i + 1].is_ascii_punctuation() => Ok(Mark::Escape),
        b'`' => { let n = run(b, i, end, b'`'); ticks_close(b, i + n, end, n).map(|close| Mark::Code { n, close }).ok_or(n) }
        c @ (b'*' | b'_') => {
            let n = run(b, i, end, c);
            let after = src[i + n..end].chars().next();
            let opens = n <= 3 && after.is_some_and(|ch| !ch.is_whitespace()) && (c == b'*' || !before().is_some_and(char::is_alphanumeric));
            opens.then(|| emph_close(src, i + n, end, c, n)).flatten().map(|close| Mark::Emph { n, close }).ok_or(n)
        }
        b'[' => link(src, i, end).map(|(text_end, end, url)| Mark::Link { text_end, end, url }).ok_or(1),
        b'h' if !style.link && !before().is_some_and(char::is_alphanumeric) => {
            let scheme = ["https://", "http://"].into_iter().find(|s| src[i..end].starts_with(s)).map_or(0, str::len);
            let z = if scheme > 0 { url_end(src, i, end) } else { i };
            if z > i + scheme && scheme > 0 { Ok(Mark::Auto { end: z }) } else { Err(1) }
        }
        _ => Err(1),
    }
}
/// The words of a line between `r`, with their inline markup, in `style`.
fn inline(doc: &mut Doc, src: &str, r: Range<usize>, style: Style) {
    let (mut i, mut plain) = (r.start, r.start);
    while i < r.end {
        let mark = match detect(src, i, r.end, style) {
            Ok(mark) => mark,
            Err(n) => { i += n; continue; }
        };
        if plain < i { doc.copy(src, plain..i, style); }
        i = match mark {
            Mark::Escape => { doc.skip(i..i + 1); doc.copy(src, i + 1..i + 2, style); i + 2 }
            Mark::Code { n, close } => {
                doc.skip(i..i + n);
                let (mut a, mut z) = (i + n, close);
                // One blank inside each end goes (`` `` `x` `` `` shows `` `x` ``).
                if z - a >= 2 && src.as_bytes()[a] == b' ' && src.as_bytes()[z - 1] == b' ' && !src[a..z].trim().is_empty() { doc.skip(a..a + 1); a += 1; z -= 1; }
                doc.copy(src, a..z, Style { code: true, ..style });
                doc.skip(z..close + n);
                close + n
            }
            Mark::Emph { n, close } => {
                doc.skip(i..i + n);
                let inner = Style { em: style.em || n != 2, strong: style.strong || n >= 2, ..style };
                inline(doc, src, i + n..close, inner);
                doc.skip(close..close + n);
                close + n
            }
            Mark::Link { text_end, end, url } => {
                doc.skip(i..i + 1);
                let from = doc.text.len();
                inline(doc, src, i + 1..text_end, Style { link: true, ..style });
                let to = doc.text.len();
                doc.skip(text_end..end);
                if to > from { doc.links.push((from..to, url)); }
                end
            }
            Mark::Auto { end } => {
                let from = doc.text.len();
                doc.copy(src, i..end, Style { link: true, ..style });
                doc.links.push((from..doc.text.len(), src[i..end].to_owned()));
                end
            }
        };
        plain = i;
    }
    if plain < r.end { doc.copy(src, plain..r.end, style); }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styled(doc: &Doc, word: &str) -> Style {
        let at = doc.text().find(word).unwrap_or_else(|| panic!("{word:?} in {:?}", doc.text()));
        doc.runs().iter().find(|(r, _)| r.start <= at && at < r.end).map(|(_, s)| *s).unwrap()
    }
    /// What a selection of the text shown from `from` to `to` copies.
    fn copied<'a>(src: &'a str, doc: &Doc, word: &str) -> &'a str {
        let at = doc.text().find(word).unwrap();
        &src[doc.source_range(at, at + word.len())]
    }

    #[test]
    fn inline_markup_shows_its_words_in_their_style() {
        let src = "a **strong** b *em* c ***both*** d `code` e ``x ` y`` f __under__ g _it_ h";
        let d = parse(src);
        assert_eq!(d.text(), "a strong b em c both d code e x ` y f under g it h");
        assert!(styled(&d, "strong").strong && !styled(&d, "strong").em);
        assert!(styled(&d, "em").em && !styled(&d, "em").strong);
        assert!(styled(&d, "both").em && styled(&d, "both").strong);
        assert!(styled(&d, "code").code && styled(&d, "x ` y").code);
        assert!(styled(&d, "under").strong && styled(&d, "it").em);
        assert_eq!(d.inline_code().len(), 2);
        assert_eq!(parse("snake_case_name and 2 * 3 * 4").text(), "snake_case_name and 2 * 3 * 4", "`_` inside words and `*` before a blank stay");
        assert_eq!(parse(r"\*not em\* and \`tick").text(), "*not em* and `tick");
    }

    #[test]
    fn unclosed_markers_are_plain_text() {
        for src in ["**open", "`tick", "*a", "[text](url", "[text] (url)", "a ** b ** c", "__x"] {
            assert_eq!(parse(src).text(), src, "{src}");
        }
    }

    #[test]
    fn links_show_their_text_and_keep_their_address() {
        let d = parse("see [the docs](https://example.com/a) or https://x.org/b. Done");
        assert_eq!(d.text(), "see the docs or https://x.org/b. Done");
        assert_eq!(d.links().iter().map(|(r, u)| (&d.text()[r.clone()], u.as_str())).collect::<Vec<_>>(), [("the docs", "https://example.com/a"), ("https://x.org/b", "https://x.org/b")]);
        assert!(styled(&d, "the docs").link);
        assert_eq!(d.link_at(d.text().find("docs").unwrap()), Some("https://example.com/a"));
        assert_eq!(d.link_at(1), None);
        assert_eq!(parse("**https://a.b/c**").links()[0].1, "https://a.b/c");
    }

    #[test]
    fn blocks_headings_lists_quotes_and_rules() {
        let src = "# Title\n## Sub ##\n#nohash\n- one\n  * two\n+ three\n1. first\n10) tenth\n> quoted *x*\n---\n\nend";
        let d = parse(src);
        assert_eq!(d.text(), format!("Title\nSub\n#nohash\n• one\n  • two\n• three\n1. first\n10) tenth\n│ quoted x\n{}\n\nend", "─".repeat(RULE)));
        assert_eq!(styled(&d, "Title").heading, 1);
        assert_eq!(styled(&d, "Sub").heading, 2);
        assert!(styled(&d, "•").marker && styled(&d, "│").marker && styled(&d, "1.").marker);
        assert!(!styled(&d, "one").marker);
        assert!(styled(&d, "x").em);
    }

    #[test]
    fn a_fenced_block_is_code_and_a_fence_cut_in_the_middle_runs_to_the_end() {
        let d = parse("before\n```rust\nlet a = **b**;\n\nx\n```\nafter");
        assert_eq!(d.text(), "before\nlet a = **b**;\n\nx\nafter");
        assert_eq!(d.code_blocks().iter().map(|r| &d.text()[r.clone()]).collect::<Vec<_>>(), ["let a = **b**;\n\nx"]);
        assert!(styled(&d, "let").block);
        let cut = parse("text\n~~~\nfn a() {\n  b");
        assert_eq!(cut.text(), "text\nfn a() {\n  b");
        assert_eq!(&cut.text()[cut.code_blocks()[0].clone()], "fn a() {\n  b");
        assert_eq!(parse("```").text(), "");
    }

    #[test]
    fn a_pipe_table_is_padded_monospace_rows() {
        let src = "| a | **bb** |\n|---|:-:|\n| ccc | d |\nafter";
        let d = parse(src);
        assert_eq!(d.text(), "a   │ bb\n────────\nccc │ d\nafter");
        assert!(styled(&d, "a").table && styled(&d, "bb").strong && styled(&d, "ccc").table && !styled(&d, "after").table);
        assert_eq!(copied(src, &d, "ccc │ d"), "ccc | d", "the padding and the bar copy the pipes they stand for, the ends not the pipes around");
        assert_eq!(copied(src, &d, "a   │ bb"), "a | **bb**");
        assert_eq!(copied(src, &d, "────────"), "---|:-:");
        assert_eq!(parse("a | b\nnot a delimiter").text(), "a | b\nnot a delimiter");
    }

    /// A selected table row copies as its cells with the `|` between them: no pipe at either end, and none of the blanks by
    /// them. A selection of several rows ends in rows too, and keeps what stands between: the pipes of the rows inside.
    #[test]
    fn a_selected_table_row_copies_without_its_outer_pipes() {
        let src = "before\n  | a | b |  \n|---|---|\n| ccc | **d** |\nafter";
        let d = parse(src);
        let first = d.text().find("a   │ b").unwrap();
        assert_eq!(copied(src, &d, "a   │ b"), "a | b");
        let row = d.text().find("ccc").unwrap();
        assert_eq!(&src[d.source_range(row, row + "ccc │ d".len())], "ccc | **d**");
        assert_eq!(&src[d.source_range(first, row + "ccc │ d".len())], "a | b |  \n|---|---|\n| ccc | **d**", "the ends are cut, the rows between keep their pipes");
        assert_eq!(&src[d.source_range(first, first)], "", "an empty selection stays empty");
        assert_eq!(&src[d.source_range(0, d.text().len())], src, "a selection that begins and ends outside the table copies the table whole");
        // a row without outer pipes has nothing to cut
        let plain = "x | y\n--|--\n1 | 2";
        assert_eq!(copied(plain, &parse(plain), "1 │ 2"), "1 | 2");
    }

    #[test]
    fn a_selection_of_the_text_shown_copies_its_source() {
        let src = "Some **bold** and `code`, [link](https://e.com) here\n- item";
        let d = parse(src);
        assert_eq!(d.text(), "Some bold and code, link here\n• item");
        assert_eq!(copied(src, &d, "bold"), "**bold**");
        assert_eq!(copied(src, &d, "code"), "`code`");
        assert_eq!(copied(src, &d, "link"), "[link](https://e.com)");
        assert_eq!(copied(src, &d, "Some"), "Some");
        assert_eq!(copied(src, &d, "• item"), "- item", "the bullet copies the marker it stands for");
        assert_eq!(copied(src, &d, "item"), "item");
        assert_eq!(&src[d.source_range(0, d.text().len())], src, "the whole text: the whole source");
        assert_eq!(d.source_range(d.text().len(), 0), 0..src.len(), "in any order");
        assert_eq!(parse("").source_range(0, 0), 0..0);
    }

    #[test]
    fn non_ascii_text_keeps_its_byte_boundaries() {
        let src = "**Привет** мир `код` — ёж\n> цитата";
        let d = parse(src);
        assert_eq!(d.text(), "Привет мир код — ёж\n│ цитата");
        assert_eq!(copied(src, &d, "Привет"), "**Привет**");
        assert_eq!(copied(src, &d, "мир"), "мир");
        assert_eq!(copied(src, &d, "код"), "`код`");
        for at in 0..=d.text().len() {
            if !d.text().is_char_boundary(at) { continue; }
            let r = d.source_range(at, at);
            assert!(src.is_char_boundary(r.start) && src.is_char_boundary(r.end), "{at}: {r:?}");
        }
        assert_eq!(parse("_слово_ и_нет_").text(), "слово и_нет_");
        assert_eq!(parse("a\r\nb").text(), "a\nb");
    }

    #[test]
    fn the_spans_carry_the_styles() {
        let d = parse("# Head\n**b** *i* `c` [l](u)\n- x");
        let base = Base { size: 10.0, color: Color { r: 1, g: 2, b: 3, a: 255 }, family: None, italic: false };
        let s = spans(&d, &base);
        let of = |t: &str| s.iter().find(|x| x.text == t).unwrap_or_else(|| panic!("{t:?} in {s:?}"));
        assert!((of("Head").size - 12.5).abs() < 1e-4 && of("Head").weight == 700);
        assert_eq!(of("b").weight, 700);
        assert!(of("i").italic);
        assert_eq!(of("c").family.as_deref(), Some("monospace"));
        assert!((of("c").size - 9.5).abs() < 1e-4);
        assert_eq!(of("l").color, rustam_style::Role::Accent.color());
        assert_eq!(of("• ").color, rustam_style::Role::TextMuted.color());
        assert_eq!(s.iter().map(|x| x.text.as_str()).collect::<String>(), d.text());
        assert_eq!(spans(&parse(""), &base).len(), 1, "an empty text is one empty span");
    }
}
