use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{ClipboardType, Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Processor, Rgb};
use rustam_proto::osc7501::{Hit, Osc7501Scanner, ParsedOsc7501, StreamState, StreamStatus, osc7501_query_reply, parse_osc7501};
use rustam_proto::{Resize, split_title};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Instant;

struct Size(Resize);
impl Dimensions for Size {
    fn total_lines(&self) -> usize { self.0.rows as usize }
    fn screen_lines(&self) -> usize { self.0.rows as usize }
    fn columns(&self) -> usize { self.0.cols as usize }
}

pub(crate) struct Listener(Sender<Event>);
impl EventListener for Listener {
    fn send_event(&self, event: Event) { let _ = self.0.send(event); }
}

/// Builds the program-facing reply to an OSC 52 read from the clipboard text.
pub type ClipboardFormatter = std::sync::Arc<dyn Fn(&str) -> String + Send + Sync>;

pub enum Action {
    Pty(Vec<u8>),
    Title(String),
    /// A changed stream status; `previous` is the state the core held before it.
    Status { status: StreamStatus, previous: Option<StreamState> },
    /// One or more BELs in a row of one chunk of output.
    Bell,
    ClipboardStore { target: String, data: Vec<u8> },
    ClipboardLoad { target: String, formatter: ClipboardFormatter },
    Reset,
}

pub struct Core {
    term: Term<Listener>,
    parser: Processor,
    rx: Receiver<Event>,
    osc: Osc7501Scanner,
    size: Resize,
    scrollback: usize,
    fg: String,
    bg: String,
    colors: BTreeMap<String, String>,
    title: Option<String>,
    status: Option<StreamStatus>,
    /// A read of the term (`snapshot`, `screen_rows`, `cursor_cell`) panicked: reads give their empty answer
    /// without touching it, and the next call that may change the core rebuilds it first (`heal`).
    broken: Cell<bool>,
    #[cfg(test)]
    panic_next: bool,
    #[cfg(test)]
    panic_read: Cell<bool>,
    #[cfg(test)]
    panic_new: bool,
}

/// Whether a status is worth a journal line: its state changed (`progress`, `msg`, `title` alone are not).
pub fn state_changed(previous: Option<&StreamState>, status: &StreamStatus) -> bool {
    previous != Some(&status.state)
}

/// The default colors of xterm's 16 palette entries, for an index the view did not send.
const XTERM16: [u32; 16] = [
    0x000000, 0xcd0000, 0x00cd00, 0xcdcd00, 0x0000ee, 0xcd00cd, 0x00cdcd, 0xe5e5e5,
    0x7f7f7f, 0xff0000, 0x00ff00, 0xffff00, 0x5c5cff, 0xff00ff, 0x00ffff, 0xffffff,
];

/// The standard xterm-256 color of a palette index 16–255 (the 6×6×6 cube, then the gray ramp).
fn xterm256(index: usize) -> Rgb {
    if index >= 232 {
        let v = (8 + 10 * (index - 232)) as u8;
        return Rgb { r: v, g: v, b: v };
    }
    let level = |n: usize| if n == 0 { 0 } else { (55 + 40 * n) as u8 };
    let i = index - 16;
    Rgb { r: level(i / 36), g: level(i / 6 % 6), b: level(i % 6) }
}

impl Core {
    fn terminal(size: &Resize, scrollback: usize) -> (Term<Listener>, Processor, Receiver<Event>) {
        let (tx, rx) = mpsc::channel();
        let config = Config { kitty_keyboard: true, scrolling_history: scrollback,
            osc52: alacritty_terminal::term::Osc52::CopyPaste, ..Config::default() };
        (Term::new(config, &Size(size.clone()), Listener(tx)), Processor::new(), rx)
    }
    pub fn new(size: Resize, scrollback: usize, fg: String, bg: String) -> Self {
        let (term, parser, rx) = Self::terminal(&size, scrollback);
        Self { term, parser, rx, osc: Osc7501Scanner::default(), size,
            scrollback, fg, bg, colors: BTreeMap::new(), title: None, status: None, broken: Cell::new(false),
            #[cfg(test)] panic_next: false, #[cfg(test)] panic_read: Cell::new(false), #[cfg(test)] panic_new: false }
    }
    /// A read of the term under the same guard as `feed`: a panic marks the core broken and gives `empty`.
    fn read<R>(&self, empty: R, f: impl FnOnce(&Term<Listener>) -> R) -> R {
        if self.broken.get() { return empty; }
        let result = catch_unwind(AssertUnwindSafe(|| {
            #[cfg(test)] if self.panic_read.take() { panic!("injected read panic"); }
            f(&self.term)
        }));
        result.unwrap_or_else(|_| { self.broken.set(true); empty })
    }
    /// A term a read found broken is rebuilt before anything else uses it.
    fn heal(&mut self, actions: &mut Vec<Action>) {
        if self.broken.replace(false) { self.recover(actions); }
    }
    /// Window title announced by the program (the single owner of this state).
    pub fn title(&self) -> Option<&str> { self.title.as_deref() }
    /// Last stream status announced by the program (the single owner of this state).
    pub fn status(&self) -> Option<&StreamStatus> { self.status.as_ref() }
    /// Size of the screen the core follows (the view's size, or the last one set).
    pub fn size(&self) -> &Resize { &self.size }
    /// Bytes that recreate this core's state in an empty core of the same size, in pieces.
    pub fn snapshot(&self) -> Vec<Vec<u8>> { self.read(Vec::new(), crate::snapshot::snapshot) }
    pub fn sync_deadline(&self) -> Option<Instant> { self.parser.sync_timeout().sync_timeout() }
    /// Ends an open synchronized block now, as its deadline would: the bytes it held reach the screen, so a
    /// snapshot taken next has them (a new view gets only the bytes printed after its snapshot).
    pub fn end_sync(&mut self) -> Vec<Action> {
        let mut actions = Vec::new();
        if self.sync_deadline().is_some() {
            self.run(&mut actions, |core| core.parser.stop_sync(&mut core.term));
        }
        actions
    }
    fn recover(&mut self, actions: &mut Vec<Action>) {
        let scrollback = self.scrollback;
        let size = self.size.clone();
        #[cfg(test)] let fail = std::mem::take(&mut self.panic_new);
        let built = catch_unwind(move || {
            #[cfg(test)] if fail { panic!("injected Term::new panic"); }
            Self::terminal(&size, scrollback)
        });
        // A size the term cannot be built at falls back to 80×24 until the view sends the next one; a term that
        // cannot be built at all is a fault of the terminal crate itself, and the process ends with it.
        let (term, parser, rx) = built.unwrap_or_else(|_| {
            self.size = Resize { cols: 80, rows: 24, ..self.size.clone() };
            Self::terminal(&self.size, scrollback)
        });
        self.term = term;
        self.parser = parser;
        self.rx = rx;
        self.osc = Osc7501Scanner::default();
        self.broken.set(false);
        actions.push(Action::Reset);
    }
    fn run(&mut self, actions: &mut Vec<Action>, f: impl FnOnce(&mut Self)) {
        self.heal(actions);
        if catch_unwind(AssertUnwindSafe(|| f(self))).is_err() { self.recover(actions); }
        self.events(actions);
    }
    fn events(&mut self, actions: &mut Vec<Action>) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::PtyWrite(s) => actions.push(Action::Pty(s.into_bytes())),
                Event::ColorRequest(index, formatter) => {
                    let color = self.color(index);
                    actions.push(Action::Pty(formatter(color).into_bytes()));
                }
                Event::TextAreaSizeRequest(formatter) => {
                    let ws = WindowSize { num_lines: self.size.rows, num_cols: self.size.cols,
                        cell_width: self.size.cell_w, cell_height: self.size.cell_h };
                    actions.push(Action::Pty(formatter(ws).into_bytes()));
                }
                Event::ClipboardStore(ty, data) => actions.push(Action::ClipboardStore {
                    target: clipboard_target(ty).into(), data: data.into_bytes() }),
                Event::ClipboardLoad(ty, formatter) => actions.push(Action::ClipboardLoad {
                    target: clipboard_target(ty).into(), formatter }),
                Event::Title(s) => {
                    let title = split_title(&s).1.to_owned();
                    if self.title.as_ref() != Some(&title) {
                        self.title = Some(title.clone());
                        actions.push(Action::Title(title));
                    }
                }
                Event::ResetTitle => {
                    if self.title.take().is_some() { actions.push(Action::Title(String::new())); }
                }
                // A run of BELs is one bell for the observers, not a message and a write per byte.
                Event::Bell if !matches!(actions.last(), Some(Action::Bell)) => actions.push(Action::Bell),
                _ => (),
            }
        }
    }
    /// The answer to `OSC 4;n;?` and `OSC 10/11/12;?`: a color the program set itself (`OSC 4;n;rgb:…`,
    /// `OSC 10;#…`, kept by the term), else the view's color (`color0`–`color15`, `foreground`, `background`,
    /// `cursor`), else the default: xterm's for the palette, the session's for text and background, the text
    /// color for the cursor.
    fn color(&self, index: usize) -> Rgb {
        const FOREGROUND: usize = 256;
        const BACKGROUND: usize = 257;
        const CURSOR: usize = 258;
        if let Some(set) = (index <= CURSOR).then(|| self.term.colors()[index]).flatten() { return set; }
        let view = |key: &str| self.colors.get(key).map(|value| rgb(value));
        match index {
            0..=15 => view(&format!("color{index}")).unwrap_or_else(|| {
                let [_, r, g, b] = XTERM16[index].to_be_bytes();
                Rgb { r, g, b }
            }),
            16..=255 => xterm256(index),
            BACKGROUND => view("background").unwrap_or_else(|| rgb(&self.bg)),
            CURSOR => view("cursor").unwrap_or_else(|| self.color(FOREGROUND)),
            _ => view("foreground").unwrap_or_else(|| rgb(&self.fg)),
        }
    }
    fn advance(&mut self, bytes: &[u8], actions: &mut Vec<Action>) {
        if bytes.is_empty() { return; }
        self.run(actions, |core| {
            #[cfg(test)] if std::mem::take(&mut core.panic_next) { panic!("injected core panic"); }
            core.parser.advance(&mut core.term, bytes);
        });
    }
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Action> {
        let mut actions = Vec::new();
        self.heal(&mut actions);
        let mut start = 0;
        for (i, &b) in bytes.iter().enumerate() {
            // The scanner follows the parser's states, so a hit ends exactly where the parser ends the sequence:
            // the bytes up to it go to the parser first, then the core's own reply.
            let Some(hit) = self.osc.byte(b) else { continue };
            self.advance(&bytes[start..=i], &mut actions);
            start = i + 1;
            match hit {
                Hit::Osc7501(payload) => match parse_osc7501(&payload) {
                    Some(ParsedOsc7501::Query) => actions.push(Action::Pty(osc7501_query_reply().to_vec())),
                    Some(ParsedOsc7501::Status(status)) if self.status.as_ref() != Some(&status) => {
                        let previous = self.status.replace(status.clone()).map(|s| s.state);
                        actions.push(Action::Status { status, previous });
                    }
                    _ => (),
                },
                Hit::Version => actions.push(Action::Pty(format!("\x1bP>|rustam {}\x1b\\", env!("CARGO_PKG_VERSION")).into_bytes())),
            }
        }
        self.advance(&bytes[start..], &mut actions);
        actions
    }
    pub fn resize(&mut self, size: Resize) -> Vec<Action> {
        self.size = size;
        let mut actions = Vec::new();
        self.run(&mut actions, |core| core.term.resize(Size(core.size.clone())));
        actions
    }
    pub fn set_colors(&mut self, colors: BTreeMap<String, String>) { self.colors = colors; }
    /// The text of the screen's rows, top to bottom, as a view's `row_text` reads them: the second cell of a wide
    /// character left out, combining marks kept, trailing blanks dropped. The core never scrolls its own display,
    /// so this is the bottom of the content too.
    pub fn screen_rows(&self) -> Vec<String> {
        self.read(Vec::new(), |term| { let grid = term.grid();
        (0..grid.screen_lines()).map(|row| {
            let line = &grid[Line(row as i32)];
            let mut text = String::new();
            for col in 0..grid.columns() {
                let cell = &line[Column(col)];
                if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) { continue; }
                text.push(cell.c);
                if let Some(extra) = cell.zerowidth() { text.extend(extra); }
            }
            text.truncate(text.trim_end().len());
            text
        }).collect() })
    }
    /// The cell of the program's cursor as (row, column) of the screen: Claude Code draws its caret there.
    pub fn cursor_cell(&self) -> Option<(usize, usize)> {
        self.read(None, |term| {
            let point = term.grid().cursor.point;
            usize::try_from(point.line.0).ok().filter(|row| *row < term.grid().screen_lines()).map(|row| (row, point.column.0))
        })
    }
    /// The program asked for bracketed paste (a paste is then framed, not typed).
    pub fn bracketed_paste(&self) -> bool { self.term.mode().contains(TermMode::BRACKETED_PASTE) }
    pub fn focus_reporting(&self) -> bool { self.term.mode().contains(TermMode::FOCUS_IN_OUT) }
    pub fn expire_sync(&mut self) -> Vec<Action> {
        let mut actions = Vec::new();
        if self.sync_deadline().is_some_and(|deadline| deadline <= Instant::now()) {
            self.run(&mut actions, |core| core.parser.stop_sync(&mut core.term));
        }
        actions
    }
}

fn clipboard_target(ty: ClipboardType) -> &'static str {
    match ty { ClipboardType::Clipboard => "clipboard", ClipboardType::Selection => "selection" }
}
fn rgb(value: &str) -> Rgb {
    let value = value.trim_start_matches('#');
    let expanded: String;
    let value = if value.len() == 3 {
        expanded = value.chars().flat_map(|c| [c, c]).collect();
        &expanded
    } else { value };
    let bytes = (0..3).map(|i| value.get(i * 2..i * 2 + 2).and_then(|s| u8::from_str_radix(s, 16).ok()).unwrap_or(0)).collect::<Vec<_>>();
    Rgb { r: bytes[0], g: bytes[1], b: bytes[2] }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn core() -> Core {
        Core::new(Resize { cols: 80, rows: 24, cell_w: 10, cell_h: 20 }, 1000,
            "cdd6f4".into(), "1e1e2e".into())
    }
    fn replies(actions: Vec<Action>) -> Vec<Vec<u8>> {
        actions.into_iter().filter_map(|a| match a { Action::Pty(b) => Some(b), _ => None }).collect()
    }
    #[test]
    fn query_precedes_da_in_one_and_split_chunks() {
        for split in 0..=9 {
            let mut c = core();
            let bytes = b"\x1b]7501;?\x07\x1b[c";
            let mut out = replies(c.feed(&bytes[..split]));
            out.extend(replies(c.feed(&bytes[split..])));
            assert!(out.len() >= 2, "{split}: {out:?}");
            assert_eq!(out[0], osc7501_query_reply());
            assert!(out[1].starts_with(b"\x1b[?"), "{out:?}");
        }
    }
    #[test]
    fn status_deduplicates_and_title_ignores_icon() {
        let mut c = core();
        let mut actions = c.feed(b"\x1b]7501;state=working:app=codex\x07\x1b]7501;state=working:app=codex\x07\x1b]7501;state=idle:app=codex\x07");
        assert_eq!(actions.iter().filter(|a| matches!(a, Action::Status { .. })).count(), 2);
        assert_eq!(c.status().map(|s| s.state.clone()), Some(rustam_proto::osc7501::StreamState::Idle));
        actions = c.feed("\x1b]0;◐ x\x07\x1b]0;◑ x\x07\x1b]0;✳ x\x07".as_bytes());
        assert_eq!(actions.iter().filter(|a| matches!(a, Action::Title(_))).count(), 1);
    }
    #[test]
    fn version_color_kitty_and_sync() {
        let mut c = core();
        let mut out = replies(c.feed(b"\x1b[>0q"));
        assert_eq!(out.remove(0), format!("\x1bP>|rustam {}\x1b\\", env!("CARGO_PKG_VERSION")).as_bytes());
        out = replies(c.feed(b"\x1b]11;?\x07"));
        assert!(out.iter().any(|b| String::from_utf8_lossy(b).contains("1e1e/1e1e/2e2e")), "{out:?}");
        out = replies(c.feed(b"\x1b[?u"));
        assert!(!out.is_empty(), "kitty keyboard query got no answer");
        c.feed(b"\x1b[?2026h");
        assert!(c.sync_deadline().is_some());
        c.feed(b"\x1b[?2026l");
        assert!(c.sync_deadline().is_none());
    }
    #[test]
    fn foreground_view_colors_size_and_focus_mode() {
        let mut c = core();
        let out = replies(c.feed(b"\x1b]10;?\x07"));
        assert!(out.iter().any(|b| String::from_utf8_lossy(b).contains("cdcd/d6d6/f4f4")), "{out:?}");
        c.set_colors(BTreeMap::from([("background".into(), "#fff".into()), ("foreground".into(), "#000000".into())]));
        let out = replies(c.feed(b"\x1b]11;?\x07\x1b]10;?\x07"));
        assert!(String::from_utf8_lossy(&out[0]).contains("ffff/ffff/ffff"), "{out:?}");
        assert!(String::from_utf8_lossy(&out[1]).contains("0000/0000/0000"), "{out:?}");
        let out = replies(c.feed(b"\x1b[14t"));
        assert_eq!(out, [b"\x1b[4;480;800t".to_vec()]);
        assert!(!c.focus_reporting());
        c.feed(b"\x1b[?1004h");
        assert!(c.focus_reporting());
    }
    #[test]
    fn clipboard_and_bell_actions() {
        let mut c = core();
        let actions = c.feed(b"\x1b]52;c;aGk=\x07\x07\x1b]52;c;?\x07");
        assert!(actions.iter().any(|a| matches!(a, Action::ClipboardStore { target, data } if target == "clipboard" && data == b"hi")));
        assert!(actions.iter().any(|a| matches!(a, Action::Bell)));
        assert!(actions.iter().any(|a| matches!(a, Action::ClipboardLoad { target, .. } if target == "clipboard")));
    }
    #[test]
    fn resize_changes_text_area_answer() {
        let mut c = core();
        c.resize(Resize { cols: 100, rows: 30, cell_w: 8, cell_h: 16 });
        assert_eq!(replies(c.feed(b"\x1b[14t")), [b"\x1b[4;480;800t".to_vec()]);
        assert_eq!(replies(c.feed(b"\x1b[18t")), [b"\x1b[8;30;100t".to_vec()]);
    }
    fn text(out: &[Vec<u8>]) -> String { out.iter().map(|b| String::from_utf8_lossy(b)).collect() }
    #[test]
    fn color_queries_answer_the_program_then_the_view_then_xterm() {
        let mut c = core();
        // Before: every index but 257 got the text color.
        assert!(text(&replies(c.feed(b"\x1b]4;1;?\x07"))).contains("4;1;rgb:cdcd/0000/0000"), "xterm red without a view");
        assert!(text(&replies(c.feed(b"\x1b]4;100;?\x07"))).contains("4;100;rgb:8787/8787/0000"), "xterm-256 cube");
        assert!(text(&replies(c.feed(b"\x1b]4;244;?\x07"))).contains("4;244;rgb:8080/8080/8080"), "xterm-256 gray");
        assert!(text(&replies(c.feed(b"\x1b]12;?\x07"))).contains("12;rgb:cdcd/d6d6/f4f4"), "cursor falls back to text");
        c.set_colors(BTreeMap::from([("color1".into(), "#B21227".into()), ("cursor".into(), "#F3F3F3".into()),
            ("background".into(), "#000000".into())]));
        assert!(text(&replies(c.feed(b"\x1b]4;1;?\x07"))).contains("4;1;rgb:b2b2/1212/2727"), "the view's palette");
        assert!(text(&replies(c.feed(b"\x1b]12;?\x07"))).contains("12;rgb:f3f3/f3f3/f3f3"), "the view's cursor");
        // Colors the program set win over the view's, until it resets them.
        c.feed(b"\x1b]4;1;rgb:12/34/56\x07\x1b]11;#102030\x07");
        assert!(text(&replies(c.feed(b"\x1b]4;1;?\x07"))).contains("4;1;rgb:1212/3434/5656"));
        assert!(text(&replies(c.feed(b"\x1b]11;?\x07"))).contains("11;rgb:1010/2020/3030"));
        c.feed(b"\x1b]104;1\x07\x1b]111\x07");
        assert!(text(&replies(c.feed(b"\x1b]4;1;?\x1b\\"))).contains("4;1;rgb:b2b2/1212/2727\x1b\\"));
        assert!(text(&replies(c.feed(b"\x1b]11;?\x07"))).contains("11;rgb:0000/0000/0000"));
    }
    #[test]
    fn a_panic_in_a_read_is_caught_and_the_next_feed_rebuilds_the_core() {
        let mut c = core();
        c.feed(b"before");
        c.panic_read.set(true);
        assert!(c.screen_rows().is_empty(), "the read panicked and gave its empty answer");
        // A broken term is not read again: no second panic, empty answers.
        assert!(c.snapshot().is_empty());
        assert_eq!(c.cursor_cell(), None);
        let actions = c.feed(b"after");
        assert!(actions.iter().any(|a| matches!(a, Action::Reset)), "the core is rebuilt and the view told");
        assert_eq!(c.screen_rows()[0], "after");
        assert_eq!(c.cursor_cell(), Some((0, 5)));
        assert!(!c.snapshot().is_empty());
        for read in 0..3 {
            let mut c = core();
            c.panic_read.set(true);
            match read { 0 => assert!(c.snapshot().is_empty()), 1 => assert_eq!(c.cursor_cell(), None), _ => assert!(c.screen_rows().is_empty()) }
            assert!(c.resize(Resize { cols: 90, rows: 20, cell_w: 10, cell_h: 20 }).iter().any(|a| matches!(a, Action::Reset)));
            assert_eq!(c.screen_rows().len(), 20);
        }
    }
    #[test]
    fn a_term_that_cannot_be_rebuilt_at_its_size_falls_back_to_80_by_24() {
        let mut c = Core::new(Resize { cols: 100, rows: 30, cell_w: 10, cell_h: 20 }, 1000, "cdd6f4".into(), "1e1e2e".into());
        c.panic_next = true;
        c.panic_new = true;
        let actions = c.feed(b"x");
        assert!(actions.iter().any(|a| matches!(a, Action::Reset)));
        assert_eq!((c.size().cols, c.size().rows), (80, 24));
        assert_eq!(c.screen_rows().len(), 24);
        c.feed(b"ok");
        assert_eq!(c.screen_rows()[0], "ok");
    }
    #[test]
    fn a_thousand_progress_updates_make_one_journal_line() {
        let mut c = core();
        let mut statuses = Vec::new();
        for n in 0..1000 {
            statuses.extend(c.feed(format!("\x1b]7501;state=working:app=codex:progress={n}:msg=step {n}\x07").as_bytes()));
        }
        statuses.extend(c.feed(b"\x1b]7501;state=idle:app=codex\x07"));
        let statuses: Vec<_> = statuses.into_iter().filter_map(|a| match a {
            Action::Status { status, previous } => Some((status, previous)), _ => None }).collect();
        assert_eq!(statuses.len(), 1001, "observers still get every changed status");
        // N = 2: the first status (no state before it) and the one change of state; progress and msg alone are not.
        let lines = statuses.iter().filter(|(status, previous)| state_changed(previous.as_ref(), status)).count();
        assert_eq!(lines, 2);
    }
    #[test]
    fn a_run_of_bels_in_one_chunk_is_one_bell() {
        let mut c = core();
        let bells = |actions: &[Action]| actions.iter().filter(|a| matches!(a, Action::Bell)).count();
        assert_eq!(bells(&c.feed(&[0x07; 16384])), 1);
        // A reply between them splits the run.
        assert_eq!(bells(&c.feed(b"\x07\x07x\x1b]7501;?\x07\x07")), 2);
        assert_eq!(bells(&c.feed(b"\x07")), 1, "the next chunk rings again");
    }
    #[test]
    fn an_unclosed_status_does_not_swallow_output_or_the_next_status() {
        let mut c = core();
        let actions = c.feed(b"\x1b]7501;state=working\x1b[0mhello\r\n\x1b]7501;state=idle\x07");
        let states: Vec<_> = actions.iter().filter_map(|a| match a { Action::Status { status, .. } => Some(status.state.clone()), _ => None }).collect();
        assert_eq!(states, [StreamState::Working, StreamState::Idle]);
        assert_eq!(c.screen_rows()[0], "hello");
        // XTVERSION with a control byte inside the CSI is still answered, once, after what precedes it.
        let out = replies(c.feed(b"\x1b[c\x1b[>\x070q"));
        assert!(out[0].starts_with(b"\x1b[?"), "{out:?}");
        assert_eq!(out[1], format!("\x1bP>|rustam {}\x1b\\", env!("CARGO_PKG_VERSION")).as_bytes());
        assert_eq!(out.len(), 2);
    }
    #[test]
    fn panic_resets_term() {
        let mut c = core();
        c.panic_next = true;
        let actions = c.feed(b"hello");
        assert!(actions.iter().any(|a| matches!(a, Action::Reset)));
        assert!(c.term.grid().display_iter().next().is_some());
    }
}
