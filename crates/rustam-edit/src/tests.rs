use unicode_segmentation::UnicodeSegmentation;

use super::*;

fn p(line: usize, col: usize) -> Pos {
    Pos { line, col }
}

fn ed(text: &str) -> Editor {
    let mut e = Editor::new();
    e.set_text(text);
    e
}

fn type_chars(e: &mut Editor, s: &str) {
    for g in s.graphemes(true) {
        e.insert(g);
    }
}

/// An «é» made of two code points, an emoji with a modifier, a flag, a «й» in both forms.
const CLUSTERS: [&str; 5] = ["e\u{301}", "👍🏽", "🇺🇦", "й", "и\u{306}"];

#[test]
fn graphemes_are_one_caret_step() {
    for g in CLUSTERS {
        let mut e = ed(&format!("a{g}b"));
        assert_eq!(e.caret(), p(0, 3), "{g}");
        e.move_caret(Move::Left, false);
        e.move_caret(Move::Left, false);
        assert_eq!(e.caret(), p(0, 1), "{g}");
        e.move_caret(Move::Right, true);
        assert_eq!(e.selected_text().as_deref(), Some(g));
        assert_eq!(e.selection(), Some((p(0, 1), p(0, 2))));
    }
}

#[test]
fn backspace_and_delete_remove_a_whole_grapheme() {
    for g in CLUSTERS {
        let mut e = ed(&format!("a{g}b"));
        e.set_caret(p(0, 2), false);
        e.backspace();
        assert_eq!(e.text(), "ab", "{g}");
        assert_eq!(e.caret(), p(0, 1));
        let mut e = ed(&format!("a{g}b"));
        e.set_caret(p(0, 1), false);
        e.delete();
        assert_eq!(e.text(), "ab", "{g}");
        assert_eq!(e.caret(), p(0, 1));
    }
}

#[test]
fn word_moves_over_cyrillic_and_line_breaks() {
    let mut e = ed("привет  мир\nещё слово");
    e.set_caret(p(0, 0), false);
    e.move_caret(Move::WordRight, false);
    assert_eq!(e.caret(), p(0, 8));
    e.move_caret(Move::WordRight, false);
    assert_eq!(e.caret(), p(1, 0));
    e.move_caret(Move::WordRight, false);
    assert_eq!(e.caret(), p(1, 4));
    e.move_caret(Move::WordRight, false);
    assert_eq!(e.caret(), p(1, 9));
    e.move_caret(Move::WordLeft, false);
    assert_eq!(e.caret(), p(1, 4));
    e.move_caret(Move::WordLeft, false);
    assert_eq!(e.caret(), p(1, 0));
    e.move_caret(Move::WordLeft, false);
    assert_eq!(e.caret(), p(0, 8));
    e.move_caret(Move::WordLeft, true);
    assert_eq!(e.selected_text().as_deref(), Some("привет  "));
}

#[test]
fn word_deletes_follow_the_word_moves() {
    let mut e = ed("one two  three");
    e.delete_word_left();
    assert_eq!(e.text(), "one two  ");
    e.delete_word_left();
    assert_eq!(e.text(), "one ");
    e.set_caret(p(0, 0), false);
    e.delete_word_right();
    assert_eq!(e.text(), "");
    e.delete_word_right();
    e.delete_word_left();
    assert_eq!(e.text(), "");
}

#[test]
fn up_down_keep_the_wanted_column_through_a_short_line() {
    let mut e = ed("abcdef\nab\nabcdef");
    e.set_caret(p(0, 5), false);
    e.move_caret(Move::Down, false);
    assert_eq!(e.caret(), p(1, 2));
    e.move_caret(Move::Down, false);
    assert_eq!(e.caret(), p(2, 5));
    e.move_caret(Move::Up, false);
    e.move_caret(Move::Up, false);
    assert_eq!(e.caret(), p(0, 5));
    e.move_caret(Move::Up, false);
    assert_eq!(e.caret(), p(0, 0));
    e.set_caret(p(2, 3), false);
    e.move_caret(Move::Down, false);
    assert_eq!(e.caret(), p(2, 6));
    e.set_caret(p(0, 4), false);
    e.move_caret(Move::PageDown(5), false);
    assert_eq!(e.caret(), p(2, 4));
    e.move_caret(Move::PageUp(2), false);
    assert_eq!(e.caret(), p(0, 4));
}

#[test]
fn line_and_text_boundaries() {
    let mut e = ed("abc\ndef");
    e.set_caret(p(0, 1), false);
    e.move_caret(Move::LineEnd, false);
    assert_eq!(e.caret(), p(0, 3));
    e.move_caret(Move::Right, false);
    assert_eq!(e.caret(), p(1, 0));
    e.move_caret(Move::Left, false);
    assert_eq!(e.caret(), p(0, 3));
    e.move_caret(Move::TextEnd, false);
    assert_eq!(e.caret(), p(1, 3));
    e.move_caret(Move::LineStart, true);
    assert_eq!(e.selected_text().as_deref(), Some("def"));
    e.move_caret(Move::TextStart, false);
    assert_eq!(e.selection(), None);
    assert_eq!(e.caret(), p(0, 0));
}

#[test]
fn shift_arrows_select_across_lines() {
    let mut e = ed("ab\ncd\nef");
    e.set_caret(p(0, 1), false);
    e.move_caret(Move::Down, true);
    e.move_caret(Move::Down, true);
    assert_eq!(e.caret(), p(2, 1));
    assert_eq!(e.selection(), Some((p(0, 1), p(2, 1))));
    assert_eq!(e.selected_text().as_deref(), Some("b\ncd\ne"));
    e.move_caret(Move::Left, false);
    assert_eq!(e.caret(), p(0, 1), "Left without Shift collapses the selection to its start");
    assert_eq!(e.selection(), None);
}

#[test]
fn multiline_paste_over_multiline_selection() {
    let mut e = ed("one\ntwo\nthree");
    e.set_caret(p(0, 1), false);
    e.set_caret(p(2, 2), true);
    e.insert("X\nY\nZ");
    assert_eq!(e.text(), "oX\nY\nZree");
    assert_eq!(e.caret(), p(2, 1));
    assert_eq!(e.lines(), ["oX", "Y", "Zree"]);
    assert!(e.undo());
    assert_eq!(e.text(), "one\ntwo\nthree");
    assert_eq!(e.selection(), Some((p(0, 1), p(2, 2))));
}

#[test]
fn crlf_and_cr_become_newlines() {
    let mut e = Editor::new();
    e.insert("a\r\nb\rc");
    assert_eq!(e.lines(), ["a", "b", "c"]);
    let e = ed("x\r\ny");
    assert_eq!(e.text(), "x\ny");
}

#[test]
fn backspace_at_line_start_joins_lines() {
    let mut e = ed("ab\ncd");
    e.set_caret(p(1, 0), false);
    e.backspace();
    assert_eq!(e.text(), "abcd");
    assert_eq!(e.caret(), p(0, 2));
    let mut e = ed("ab\ncd");
    e.set_caret(p(0, 2), false);
    e.delete();
    assert_eq!(e.text(), "abcd");
    e.move_caret(Move::TextStart, false);
    e.backspace();
    assert_eq!(e.text(), "abcd");
}

#[test]
fn newline_splits_a_line_at_the_caret() {
    let mut e = ed("abcd");
    e.set_caret(p(0, 2), false);
    e.newline();
    assert_eq!(e.lines(), ["ab", "cd"]);
    assert_eq!(e.caret(), p(1, 0));
}

#[test]
fn undo_takes_back_a_typed_word_at_once() {
    let mut e = Editor::new();
    type_chars(&mut e, "hello");
    e.insert(" ");
    type_chars(&mut e, "world");
    assert_eq!(e.text(), "hello world");
    assert!(e.undo());
    assert_eq!(e.text(), "hello ");
    assert!(e.undo());
    assert_eq!(e.text(), "hello");
    assert!(e.undo());
    assert_eq!(e.text(), "");
    assert_eq!(e.caret(), p(0, 0));
    assert!(!e.undo());
    assert!(e.redo());
    assert_eq!(e.text(), "hello");
    assert_eq!(e.caret(), p(0, 5));
}

#[test]
fn a_paste_is_one_step() {
    let mut e = Editor::new();
    e.insert("hello world\nsecond");
    e.insert("!");
    assert!(e.undo());
    assert_eq!(e.text(), "hello world\nsecond");
    assert!(e.undo());
    assert_eq!(e.text(), "");
    assert!(!e.undo());
}

#[test]
fn undo_of_a_selection_delete_restores_the_selection() {
    let mut e = ed("hello");
    e.set_caret(p(0, 1), false);
    e.set_caret(p(0, 4), true);
    e.backspace();
    assert_eq!(e.text(), "ho");
    assert_eq!(e.selection(), None);
    assert!(e.undo());
    assert_eq!(e.text(), "hello");
    assert_eq!(e.selection(), Some((p(0, 1), p(0, 4))));
    assert_eq!(e.caret(), p(0, 4));
    assert!(e.redo());
    assert_eq!(e.text(), "ho");
    assert_eq!(e.caret(), p(0, 1));
}

#[test]
fn a_new_change_after_undo_drops_the_redo_branch() {
    let mut e = Editor::new();
    e.insert("a");
    assert!(e.undo());
    assert!(e.redo());
    assert!(e.undo());
    e.insert("b");
    assert!(!e.redo());
    assert_eq!(e.text(), "b");
}

#[test]
fn consecutive_backspaces_are_one_step_and_a_move_closes_the_run() {
    let mut e = ed("abc");
    e.backspace();
    e.backspace();
    e.backspace();
    assert_eq!(e.text(), "");
    assert!(e.undo());
    assert_eq!(e.text(), "abc");
    assert_eq!(e.caret(), p(0, 3));
    assert!(e.redo());
    assert_eq!(e.text(), "");

    let mut e = ed("abcd");
    e.backspace();
    e.move_caret(Move::Left, false);
    e.backspace();
    assert_eq!(e.text(), "ac");
    assert!(e.undo());
    assert_eq!(e.text(), "abc");
}

#[test]
fn a_move_between_typed_letters_closes_the_run() {
    let mut e = Editor::new();
    type_chars(&mut e, "ab");
    e.move_caret(Move::Left, false);
    e.move_caret(Move::Right, false);
    type_chars(&mut e, "cd");
    assert!(e.undo());
    assert_eq!(e.text(), "ab");
    assert!(e.undo());
    assert_eq!(e.text(), "");
}

#[test]
fn the_1001st_step_pushes_out_the_first() {
    let mut e = Editor::new();
    for _ in 0..1001 {
        e.insert(" ");
    }
    let mut n = 0;
    while e.undo() {
        n += 1;
    }
    assert_eq!(n, 1000);
    assert_eq!(e.text(), " ");
}

#[test]
fn preedit_is_not_text_not_undo_not_revision() {
    let mut e = ed("ab");
    let rev = e.revision();
    e.set_preedit("你", Some(3));
    assert_eq!(e.text(), "ab");
    assert_eq!(e.revision(), rev);
    assert_eq!(e.preedit(), Some(("你", Some(3))));
    e.move_caret(Move::Left, false);
    e.insert("x");
    assert_eq!(e.preedit(), Some(("你", Some(3))), "the preview stays through edits and movement");
    assert!(e.undo());
    assert_eq!(e.text(), "ab");
    assert!(!e.undo(), "the preview did not get into the undo history");
    assert_eq!(e.preedit(), Some(("你", Some(3))));
    e.set_preedit("", None);
    assert_eq!(e.preedit(), None);
}

#[test]
fn commit_preedit_is_one_undo_step() {
    let mut e = ed("ab");
    type_chars(&mut e, "c");
    e.set_preedit("你好", None);
    e.commit_preedit("你");
    assert_eq!(e.preedit(), None);
    assert_eq!(e.text(), "abc你");
    e.set_preedit("好", None);
    e.clear_preedit();
    assert_eq!(e.preedit(), None);
    assert!(e.undo());
    assert_eq!(e.text(), "abc");
    assert!(e.undo());
    assert_eq!(e.text(), "ab");
}

#[test]
fn set_caret_clamps_to_the_text() {
    let mut e = ed("ab\ncde");
    e.set_caret(p(9, 9), false);
    assert_eq!(e.caret(), p(1, 3));
    e.set_caret(p(0, 9), false);
    assert_eq!(e.caret(), p(0, 2));
    e.set_caret(p(1, 0), true);
    assert_eq!(e.selection(), Some((p(0, 2), p(1, 0))));
}

#[test]
fn select_word_at_picks_a_word_or_a_space_run() {
    let mut e = ed("hello  world");
    e.select_word_at(p(0, 1));
    assert_eq!(e.selected_text().as_deref(), Some("hello"));
    e.select_word_at(p(0, 6));
    assert_eq!(e.selected_text().as_deref(), Some("  "));
    e.select_word_at(p(0, 99));
    assert_eq!(e.selected_text().as_deref(), Some("world"));
    let mut e = ed("a\n\nb");
    e.select_word_at(p(1, 0));
    assert_eq!(e.selection(), None);
}

#[test]
fn revision_grows_with_text_changes_only() {
    let mut e = ed("abc");
    let r = e.revision();
    e.move_caret(Move::Left, false);
    e.move_caret(Move::WordLeft, true);
    e.set_caret(p(0, 1), false);
    e.select_all();
    e.set_preedit("x", None);
    assert_eq!(e.revision(), r);
    e.insert("d");
    let r1 = e.revision();
    assert!(r1 > r);
    assert!(e.undo());
    assert!(e.revision() > r1);
}

#[test]
fn cut_returns_the_selection_and_removes_it() {
    let mut e = ed("hello world");
    assert_eq!(e.cut(), None);
    e.set_caret(p(0, 0), false);
    e.set_caret(p(0, 6), true);
    assert_eq!(e.cut().as_deref(), Some("hello "));
    assert_eq!(e.text(), "world");
    assert!(e.undo());
    assert_eq!(e.text(), "hello world");
}

// ---- property check: random actions against a naive model ----

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// The naive model: the text is a vector of graphemes (a line break is a grapheme too), the caret and the anchor are indices into it.
#[derive(Default)]
struct Model {
    g: Vec<String>,
    caret: usize,
    anchor: usize,
}

fn model_ws(g: &[String]) -> Vec<bool> {
    g.iter().map(|s| s.chars().next().is_some_and(char::is_whitespace)).collect()
}

impl Model {
    fn from_text(t: &str) -> Model {
        let g: Vec<String> = t.graphemes(true).map(String::from).collect();
        Model { caret: g.len(), anchor: g.len(), g }
    }

    fn text(&self) -> String {
        self.g.concat()
    }

    fn sel(&self) -> Option<(usize, usize)> {
        (self.caret != self.anchor).then(|| (self.caret.min(self.anchor), self.caret.max(self.anchor)))
    }

    fn remove(&mut self, a: usize, b: usize) {
        self.g.drain(a..b);
        self.caret = a;
        self.anchor = a;
    }

    fn delete_selection(&mut self) -> bool {
        match self.sel() {
            Some((a, b)) => {
                self.remove(a, b);
                true
            }
            None => false,
        }
    }

    fn insert(&mut self, t: &str) {
        let t = t.replace("\r\n", "\n").replace('\r', "\n");
        if t.is_empty() && self.sel().is_none() {
            return;
        }
        self.delete_selection();
        let ins: Vec<String> = t.graphemes(true).map(String::from).collect();
        let n = ins.len();
        self.g.splice(self.caret..self.caret, ins);
        self.caret += n;
        self.anchor = self.caret;
    }

    fn go(&mut self, to: usize, extend: bool) {
        self.caret = to;
        if !extend {
            self.anchor = to;
        }
    }

    fn word_left(&self) -> usize {
        let ws = model_ws(&self.g);
        let mut i = self.caret;
        while i > 0 && ws[i - 1] {
            i -= 1;
        }
        while i > 0 && !ws[i - 1] {
            i -= 1;
        }
        i
    }

    fn word_right(&self) -> usize {
        let ws = model_ws(&self.g);
        let mut i = self.caret;
        while i < ws.len() && !ws[i] {
            i += 1;
        }
        while i < ws.len() && ws[i] {
            i += 1;
        }
        i
    }
}

fn flat(e: &Editor, pos: Pos) -> usize {
    let mut n = 0;
    for l in &e.lines()[..pos.line] {
        n += l.graphemes(true).count() + 1;
    }
    n + pos.col
}

fn assert_inside(e: &Editor) {
    for l in e.lines() {
        assert!(!l.contains('\n') && !l.contains('\r'));
    }
    let ok = |p: Pos| p.line < e.lines().len() && p.col <= e.lines()[p.line].graphemes(true).count();
    assert!(ok(e.caret()), "the caret is outside the text: {:?}", e.caret());
    if let Some((a, b)) = e.selection() {
        assert!(ok(a) && ok(b) && a < b, "the selection is outside the text: {a:?} {b:?}");
    }
}

fn assert_same(e: &Editor, m: &Model, what: &str) {
    assert_eq!(e.text(), m.text(), "{what}");
    assert_eq!(flat(e, e.caret()), m.caret, "the caret after {what}");
    let want = m.sel();
    let got = e.selection().map(|(a, b)| (flat(e, a), flat(e, b)));
    assert_eq!(got, want, "the selection after {what}");
    assert_inside(e);
}

#[test]
fn random_actions_match_a_naive_model() {
    const POOL: [&str; 15] = [
        "a",
        "b",
        "ы",
        " ",
        "  ",
        "\n",
        "hello world",
        "e\u{301}",
        "👍🏽",
        "🇺🇦",
        "и\u{306}",
        "line1\r\nline2",
        "\r",
        "слово ",
        "x\ny\nz",
    ];
    for seed in 1..=20u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut e = Editor::new();
        let mut m = Model::default();
        for _segment in 0..4 {
            // the start of a segment: the history is empty, the model is copied from the editor
            let start_text = e.text();
            e.set_text(&start_text);
            m = Model::from_text(&start_text);
            for step in 0..500 {
                let extend = rng.below(2) == 0;
                let what = match rng.below(16) {
                    0..=3 => {
                        let t = POOL[rng.below(POOL.len())];
                        e.insert(t);
                        m.insert(t);
                        format!("insert {t:?}")
                    }
                    4 => {
                        e.newline();
                        m.insert("\n");
                        "newline".into()
                    }
                    5 => {
                        e.backspace();
                        if !m.delete_selection() && m.caret > 0 {
                            m.remove(m.caret - 1, m.caret);
                        }
                        "backspace".into()
                    }
                    6 => {
                        e.delete();
                        if !m.delete_selection() && m.caret < m.g.len() {
                            m.remove(m.caret, m.caret + 1);
                        }
                        "delete".into()
                    }
                    7 => {
                        e.delete_word_left();
                        if !m.delete_selection() {
                            m.remove(m.word_left(), m.caret);
                        }
                        "delete_word_left".into()
                    }
                    8 => {
                        e.delete_word_right();
                        if !m.delete_selection() {
                            m.remove(m.caret, m.word_right());
                        }
                        "delete_word_right".into()
                    }
                    9 => {
                        e.move_caret(Move::Left, extend);
                        let to = match m.sel() {
                            Some((a, _)) if !extend => a,
                            _ => m.caret.saturating_sub(1),
                        };
                        m.go(to, extend);
                        format!("left {extend}")
                    }
                    10 => {
                        e.move_caret(Move::Right, extend);
                        let to = match m.sel() {
                            Some((_, b)) if !extend => b,
                            _ => (m.caret + 1).min(m.g.len()),
                        };
                        m.go(to, extend);
                        format!("right {extend}")
                    }
                    11 => {
                        e.move_caret(Move::WordLeft, extend);
                        m.go(m.word_left(), extend);
                        format!("word_left {extend}")
                    }
                    12 => {
                        e.move_caret(Move::WordRight, extend);
                        m.go(m.word_right(), extend);
                        format!("word_right {extend}")
                    }
                    13 => {
                        if rng.below(2) == 0 {
                            e.move_caret(Move::TextStart, extend);
                            m.go(0, extend);
                        } else {
                            e.move_caret(Move::TextEnd, extend);
                            m.go(m.g.len(), extend);
                        }
                        format!("text edge {extend}")
                    }
                    14 => {
                        e.select_all();
                        m.anchor = 0;
                        m.caret = m.g.len();
                        "select_all".into()
                    }
                    _ => {
                        let got = e.cut();
                        let want = m.sel().map(|(a, b)| m.g[a..b].concat());
                        assert_eq!(got, want, "cut, seed {seed}, step {step}");
                        if let Some((a, b)) = m.sel() {
                            m.remove(a, b);
                        }
                        "cut".into()
                    }
                };
                assert_same(&e, &m, &format!("{what}, seed {seed}, step {step}"));
            }
            let end_text = e.text();
            while e.undo() {}
            assert_eq!(e.text(), start_text, "undo everything, seed {seed}");
            if start_text.is_empty() {
                assert!(e.is_empty());
            }
            assert_inside(&e);
            while e.redo() {}
            assert_eq!(e.text(), end_text, "redo everything, seed {seed}");
            assert_inside(&e);
        }
        assert_eq!(e.text(), m.text());
    }
}

/// A view that keeps something per line follows the text by the splices: replaying them on a copy of the old line count
/// gives the new one, line for line where the text did not change; a whole new text, or a view too far behind, gets none.
#[test]
fn splices_lead_from_an_old_revision_to_the_lines_now() {
    let mut e = ed("one\ntwo\nthree");
    let at = e.revision();
    assert_eq!(e.splices_since(at), Some(Vec::new()), "nothing changed");
    // The view's copy: each line by its text.
    let mut view: Vec<Option<String>> = e.lines().iter().cloned().map(Some).collect();
    e.set_caret(p(1, 3), false);
    e.insert("x\ny\nz");
    e.set_caret(p(0, 0), false);
    e.delete();
    e.set_caret(p(2, 1), false);
    e.backspace();
    e.undo();
    let splices = e.splices_since(at).expect("remembered");
    assert_eq!(splices.len(), 4, "one per change, the undo too");
    for s in splices {
        view.splice(s.at..s.at + s.removed, std::iter::repeat_n(None, s.inserted));
    }
    assert_eq!(view.len(), e.lines().len());
    for (kept, line) in view.iter().zip(e.lines()) {
        if let Some(kept) = kept {
            assert_eq!(kept, line, "a line no splice touched is the same line");
        }
    }
    assert_eq!(view.last(), Some(&Some("three".to_string())), "the untouched last line is kept");
    assert_eq!(e.splices_since(e.revision() + 1), None, "a revision from the future");
    let before = e.revision();
    e.set_text("new");
    assert_eq!(e.splices_since(before), None, "a whole new text");
    let before = e.revision();
    for _ in 0..=MAX_SPLICES {
        e.insert("a");
    }
    assert_eq!(e.splices_since(before), None, "more changes than are remembered");
    assert_eq!(e.splices_since(e.revision() - 1).map(|s| s.len()), Some(1));
}
