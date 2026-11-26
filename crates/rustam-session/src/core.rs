use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{ClipboardType, Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Processor, Rgb};
use rustam_proto::osc7501::{Hit, Osc7501Scanner, ParsedOsc7501, StreamState, StreamStatus, osc7501_query_reply, parse_osc7501};
use rustam_inputbox::LaidRow;
use rustam_proto::{Resize, split_title};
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
    #[cfg(test)]
    panic_next: bool,
    #[cfg(test)]
    panic_read: bool,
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
            osc52: alacritty_terminal::term::Osc52::CopyPaste,
            xtversion: Some(format!("rustam {}", env!("CARGO_PKG_VERSION"))), ..Config::default() };
        (Term::new(config, &Size(size.clone()), Listener(tx)), Processor::new(), rx)
    }
    pub fn new(size: Resize, scrollback: usize, fg: String, bg: String) -> Self {
        let (term, parser, rx) = Self::terminal(&size, scrollback);
        Self { term, parser, rx, osc: Osc7501Scanner::default(), size,
            scrollback, fg, bg, colors: BTreeMap::new(), title: None, status: None,
            #[cfg(test)] panic_next: false, #[cfg(test)] panic_read: false, #[cfg(test)] panic_new: false }
    }
    /// A read of the term under the same guard as `feed`: a panic rebuilds the term at once, as a panicking feed
    /// does (`Action::Reset` in `actions`), and this read gives `empty`; the next one reads the new term.
    fn read<R>(&mut self, actions: &mut Vec<Action>, empty: R, f: impl FnOnce(&Term<Listener>) -> R) -> R {
        #[cfg(test)] let inject = std::mem::take(&mut self.panic_read);
        let term = &self.term;
        let result = catch_unwind(AssertUnwindSafe(|| {
            #[cfg(test)] if inject { panic!("injected read panic"); }
            f(term)
        }));
        result.unwrap_or_else(|_| { self.recover(actions); empty })
    }
    /// The next read of the term panics, as a fault inside the terminal crate would.
    #[cfg(test)]
    pub(crate) fn panic_on_next_read(&mut self) { self.panic_read = true; }
    /// Window title announced by the program (the single owner of this state).
    pub fn title(&self) -> Option<&str> { self.title.as_deref() }
    /// Last stream status announced by the program (the single owner of this state).
    pub fn status(&self) -> Option<&StreamStatus> { self.status.as_ref() }
    /// The program that told the status is gone (its shell has its terminal back, hour-crit-05 B3): the status is no
    /// one's any more. The observers hear it as `clear`, which every window reads as nothing told.
    pub fn clear_status(&mut self) -> Option<Action> {
        let previous = self.status.take()?;
        let state = previous.state.clone();
        Some(Action::Status { status: StreamStatus { state: StreamState::Clear, ..previous }, previous: Some(state) })
    }
    /// Size of the screen the core follows (the view's size, or the last one set).
    pub fn size(&self) -> &Resize { &self.size }
    /// Bytes that recreate this core's state in an empty core of the same size, in pieces.
    pub fn snapshot(&mut self, actions: &mut Vec<Action>) -> Vec<Vec<u8>> {
        self.read(actions, Vec::new(), crate::snapshot::snapshot)
    }
    /// Rows whose wrap flag the snapshot's stream loses (`snapshot::lost_wraps`); empty after a panic of the term.
    pub fn snapshot_wraps(&mut self, actions: &mut Vec<Action>) -> Vec<u16> {
        self.read(actions, Vec::new(), crate::snapshot::lost_wraps)
    }
    /// The visible screen alone as a stream (`snapshot::screen_snapshot`); empty after a panic of the term.
    pub fn screen(&mut self, actions: &mut Vec<Action>) -> Vec<u8> {
        self.read(actions, Vec::new(), crate::snapshot::screen_snapshot)
    }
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
        actions.push(Action::Reset);
    }
    fn run(&mut self, actions: &mut Vec<Action>, f: impl FnOnce(&mut Self)) {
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
                    // Claude Code writes one status line per agent: its main turn's without an `id`, each subagent's
                    // with `id=<agent id>` (and `state=clear:id=<agent id>` when that subagent's line goes away).
                    // The session's status is its main turn's; the subagents are the agent set's, from the hooks.
                    Some(ParsedOsc7501::Status(status)) if status.id.is_some() => (),
                    Some(ParsedOsc7501::Status(status)) if self.status.as_ref() != Some(&status) => {
                        let previous = self.status.replace(status.clone()).map(|s| s.state);
                        actions.push(Action::Status { status, previous });
                    }
                    _ => (),
                },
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
    /// The screen's rows, top to bottom, as a view's `TermCore::row_cells` lays them out: each character with the
    /// column of its cell and the cells it takes by the cell's flags (2 for `WIDE_CHAR`, the second cell left out,
    /// 0 for a combining mark), trailing blanks dropped. The core never scrolls its own display, so this is the
    /// bottom of the content too.
    pub fn screen_rows(&mut self, actions: &mut Vec<Action>) -> Vec<LaidRow> {
        self.read(actions, Vec::new(), |term| { let grid = term.grid();
        (0..grid.screen_lines()).map(|row| {
            let line = &grid[Line(row as i32)];
            let mut cells = Vec::new();
            for col in 0..grid.columns() {
                let cell = &line[Column(col)];
                if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) { continue; }
                cells.push((cell.c, col, if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 }));
                if let Some(extra) = cell.zerowidth() { cells.extend(extra.iter().map(|&c| (c, col, 0))); }
            }
            while cells.last().is_some_and(|&(c, ..)| c.is_whitespace()) { cells.pop(); }
            cells.into_iter().collect()
        }).collect() })
    }
    /// The cell of the program's cursor as (row, column) of the screen: Claude Code draws its caret there.
    pub fn cursor_cell(&mut self, actions: &mut Vec<Action>) -> Option<(usize, usize)> {
        self.read(actions, None, |term| {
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
    use rustam_inputbox::ScreenRow;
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
    fn a_subagent_status_line_is_not_the_sessions_status() {
        // rustam-11 on 26.11 00:21: the turn goes on while a subagent ends; Claude Code clears that subagent's line
        // (`state=clear:id=<agent id>`), and the session's status said Clear (a blue dot) for a working turn.
        let mut c = core();
        let states = |actions: Vec<Action>| -> Vec<StreamState> {
            actions.into_iter().filter_map(|a| match a { Action::Status { status, .. } => Some(status.state), _ => None }).collect()
        };
        assert_eq!(states(c.feed(b"\x1b]7501;state=working:app=claude-code\x07")), [StreamState::Working]);
        let title = "\x1b]7501;state=working:app=claude-code:id=a7468a4da2444390c:title=bw==\x07";
        assert!(states(c.feed(title.as_bytes())).is_empty());
        assert!(states(c.feed(b"\x1b]7501;state=done:app=claude-code:id=a7468a4da2444390c\x07")).is_empty());
        assert!(states(c.feed(b"\x1b]7501;state=clear:id=a7468a4da2444390c\x07")).is_empty());
        let status = c.status().expect("the main turn's status");
        assert_eq!((&status.state, status.id.as_deref()), (&StreamState::Working, None));
        // The main turn's own end is still seen, with the state it ended from.
        let actions = c.feed(b"\x1b]7501;state=done:app=claude-code\x07");
        assert!(matches!(&actions[..], [Action::Status { status, previous: Some(StreamState::Working) }] if status.state == StreamState::Done));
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
    fn is_da(reply: &[u8]) -> bool { reply.starts_with(b"\x1b[?") && reply.ends_with(b"c") }
    fn version_reply() -> Vec<u8> { format!("\x1bP>|rustam {}\x1b\\", env!("CARGO_PKG_VERSION")).into_bytes() }
    #[test]
    fn replies_come_in_the_order_of_the_requests() {
        let mut c = core();
        let out = replies(c.feed(b"\x1b[c\x1b[>q\x1b[c"));
        assert_eq!(out.len(), 3, "{out:?}");
        assert!(is_da(&out[0]) && is_da(&out[2]), "{out:?}");
        assert_eq!(out[1], version_reply());
    }
    #[test]
    fn replies_inside_a_synchronized_block_come_after_it_in_the_order_of_the_requests() {
        let mut c = core();
        let held = replies(c.feed(b"\x1b[?2026h\x1b[c\x1b[>q\x1b[c"));
        assert!(held.is_empty(), "the block holds every reply: {held:?}");
        let out = replies(c.feed(b"\x1b[?2026l"));
        assert_eq!(out.len(), 3, "{out:?}");
        assert!(is_da(&out[0]) && is_da(&out[2]), "{out:?}");
        assert_eq!(out[1], version_reply());
    }
    #[test]
    fn only_xtversion_without_a_parameter_or_with_zero_is_answered() {
        let mut c = core();
        assert_eq!(replies(c.feed(b"\x1b[>0q")), [version_reply()]);
        assert!(replies(c.feed(b"\x1b[>1q")).is_empty());
        assert!(replies(c.feed(b"\x1b[>0;1q")).is_empty());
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
    /// The rows' text, as a test reads them.
    fn rows(c: &mut Core) -> Vec<String> {
        c.screen_rows(&mut Vec::new()).iter().map(|row| row.text().to_owned()).collect()
    }
    #[test]
    fn a_panic_in_a_read_rebuilds_the_core_at_once() {
        for read in 0..3 {
            let mut c = core();
            c.feed(b"before");
            c.panic_read = true;
            let mut actions = Vec::new();
            match read {
                0 => assert!(c.snapshot(&mut actions).is_empty()),
                1 => assert_eq!(c.cursor_cell(&mut actions), None),
                _ => assert!(c.screen_rows(&mut actions).is_empty()),
            }
            assert!(matches!(actions.as_slice(), [Action::Reset]), "{read}: rebuilt at the read, the view told");
            // The next read, with no feed or resize between, is of the new term: its blank screen, not nothing.
            let mut after = Vec::new();
            assert_eq!(rows(&mut c), vec![String::new(); 24], "{read}");
            assert_eq!(c.cursor_cell(&mut after), Some((0, 0)), "{read}");
            assert!(!c.snapshot(&mut after).is_empty(), "{read}");
            assert!(after.is_empty(), "{read}: no second reset");
            assert!(!c.feed(b"after").iter().any(|a| matches!(a, Action::Reset)), "{read}: nothing waits for a feed");
            assert_eq!(rows(&mut c)[0], "after");
        }
    }
    #[test]
    fn rows_carry_the_cores_columns_and_widths() {
        let mut c = core();
        c.feed("a\u{2705}b e\u{301}".as_bytes());
        let row = c.screen_rows(&mut Vec::new()).swap_remove(0);
        assert_eq!(row.text(), "a\u{2705}b e\u{301}");
        assert_eq!(row.cells(), [('a', 0, 1), ('\u{2705}', 1, 2), ('b', 3, 1), (' ', 4, 1), ('e', 5, 1), ('\u{301}', 5, 0)]);
    }
    #[test]
    fn a_term_that_cannot_be_rebuilt_at_its_size_falls_back_to_80_by_24() {
        let mut c = Core::new(Resize { cols: 100, rows: 30, cell_w: 10, cell_h: 20 }, 1000, "cdd6f4".into(), "1e1e2e".into());
        c.panic_next = true;
        c.panic_new = true;
        let actions = c.feed(b"x");
        assert!(actions.iter().any(|a| matches!(a, Action::Reset)));
        assert_eq!((c.size().cols, c.size().rows), (80, 24));
        assert_eq!(rows(&mut c).len(), 24);
        c.feed(b"ok");
        assert_eq!(rows(&mut c)[0], "ok");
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
        assert_eq!(rows(&mut c)[0], "hello");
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
