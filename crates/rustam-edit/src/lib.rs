//! Данные многострочного поля ввода: текст, каретка, выделение, отмена и возврат, предпросмотр набора (IME).
//!
//! Без рисования, без Wayland, без буфера обмена: текст для копирования отдаётся (`selected_text`, `cut`), текст для
//! вставки принимается (`insert`). Позиции — в графемах (видимых знаках): «é» из двух кодовых точек, эмодзи с
//! модификатором и флаг — один шаг каретки. Правила движения по словам, выделения и удаления перенесены из
//! однострочного редактора панели; пробельные знаки (и перевод строки) — разделители слов.
//!
//! Отмена: шаг хранит изменённый отрезок (начало, удалённое, вставленное) и состояние каретки до и после.
//! Склейка шагов определяется видом действий, а не временем.

use std::collections::VecDeque;

use unicode_segmentation::UnicodeSegmentation;

/// Глубина отмены: старые шаги отбрасываются.
const MAX_STEPS: usize = 1000;

/// Позиция в тексте: строка и столбец в графемах.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

impl Pos {
    pub const START: Pos = Pos { line: 0, col: 0 };
}

/// Движение каретки.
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

/// Позиция в строках и байтах строки: не зависит от того, как склеиваются графемы после правки.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bp {
    line: usize,
    byte: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// вставка одной графемы без пробельных знаков — склеивается с соседними такими же
    Typing,
    /// удаление одной графемы назад — склеивается с соседними такими же
    Backspace,
    /// всё остальное — всегда отдельный шаг
    Other,
}

#[derive(Clone, Debug)]
struct Step {
    start: Bp,
    removed: String,
    inserted: String,
    /// (каретка, якорь) до шага
    before: (Pos, Pos),
    /// (каретка, якорь) после шага
    after: (Pos, Pos),
    kind: Kind,
}

#[derive(Clone, Debug)]
pub struct Editor {
    /// всегда хотя бы одна строка; в строках нет '\n'
    lines: Vec<String>,
    caret: Pos,
    /// другой конец выделения (равен каретке, когда выделения нет)
    anchor: Pos,
    /// желаемый столбец для Up/Down; сбрасывается любым другим движением
    want_col: Option<usize>,
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    /// последний шаг отмены можно склеить со следующим однотипным действием
    open: bool,
    /// (текст, положение курсора в нём в байтах — как отдаёт метод ввода)
    preedit: Option<(String, Option<usize>)>,
    revision: u64,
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

/// Где кончается `text`, вставленный с позиции `start`.
fn end_of(start: Bp, text: &str) -> Bp {
    let breaks = text.matches('\n').count();
    if breaks == 0 {
        Bp { line: start.line, byte: start.byte + text.len() }
    } else {
        let last = text.rsplit('\n').next().map_or(0, str::len);
        Bp { line: start.line + breaks, byte: last }
    }
}

/// Начало слова левее `f` (Ctrl+Left): пропустить пробельные, потом серию непробельных.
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

/// Начало следующего слова (Ctrl+Right): пропустить непробельные, потом пробельные.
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
            scroll: 0,
        }
    }

    /// How far the view of a one-line field scrolls its text to the left, device pixels (GTK's `GtkText::scroll_offset`): kept
    /// here for the view, which sets it from its layout after drawing. The editor itself does not use it.
    pub fn scroll(&self) -> i32 {
        self.scroll
    }

    pub fn set_scroll(&mut self, px: i32) {
        self.scroll = px;
    }

    // ---- чтение ----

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

    /// Упорядоченные концы выделения; `None` — выделения нет.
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

    /// Растёт при каждом изменении текста (в том числе отмене и возврате); от каретки и предпросмотра не меняется.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    // ---- каретка и выделение ----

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

    /// Щелчок и протяжка мышью; позиция прижимается к тексту.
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

    /// Двойной щелчок: серия графем того же рода (слово или пробелы) в строке.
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

    // ---- правки ----

    /// Заменяет текст целиком: каретка в конец, история отмены очищается.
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
    }

    /// Вставка заменяет выделение; `\r\n` и `\r` становятся `\n`.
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

    /// Выделенный текст и его удаление; без выделения — `None` и ничего не меняется.
    pub fn cut(&mut self) -> Option<String> {
        let text = self.selected_text()?;
        self.delete_selection();
        Some(text)
    }

    // ---- отмена ----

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

    // ---- предпросмотр набора ----

    /// Предпросмотр у каретки; в текст, отмену и `revision` не входит. Пустой текст убирает предпросмотр.
    /// `cursor` — смещение курсора внутри предпросмотра в байтах (как отдаёт метод ввода).
    pub fn set_preedit(&mut self, text: &str, cursor: Option<usize>) {
        self.preedit = if text.is_empty() { None } else { Some((text.to_string(), cursor)) };
    }

    pub fn preedit(&self) -> Option<(&str, Option<usize>)> {
        self.preedit.as_ref().map(|(t, c)| (t.as_str(), *c))
    }

    /// Предпросмотр убирается, `text` вставляется одним шагом отмены.
    pub fn commit_preedit(&mut self, text: &str) {
        self.preedit = None;
        self.insert_impl(text, false);
    }

    pub fn clear_preedit(&mut self) {
        self.preedit = None;
    }

    // ---- внутреннее ----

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

    /// Номер графемы во всём тексте, где перевод строки считается одной графемой.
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

    /// Для каждой графемы текста — пробельная ли; между строками — перевод строки (пробельный).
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

    /// Вертикальное движение; в начале текста Up уходит в начало, в конце Down — в конец.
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

    /// Заменяет отрезок `start..end` на `ins`; возвращает удалённый текст.
    fn splice(&mut self, start: Bp, end: Bp, ins: &str) -> String {
        let removed = self.slice(start, end);
        let mut joined = self.lines[start.line][..start.byte].to_string();
        joined.push_str(ins);
        joined.push_str(&self.lines[end.line][end.byte..]);
        let new: Vec<String> = joined.split('\n').map(String::from).collect();
        self.lines.splice(start.line..=end.line, new);
        self.revision += 1;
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

    /// Единственный путь правки текста: меняет текст, ставит каретку после вставленного, пишет шаг отмены.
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
