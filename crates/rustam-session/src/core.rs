use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{ClipboardType, Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Processor, Rgb};
use rustam_proto::osc7501::{Osc7501Scanner, ParsedOsc7501, StreamState, StreamStatus, osc7501_query_reply, parse_osc7501};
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
    version_prefix: Vec<u8>,
    size: Resize,
    scrollback: usize,
    fg: String,
    bg: String,
    colors: BTreeMap<String, String>,
    title: Option<String>,
    status: Option<StreamStatus>,
    #[cfg(test)]
    panic_next: bool,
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
        Self { term, parser, rx, osc: Osc7501Scanner::default(), version_prefix: Vec::new(), size,
            scrollback, fg, bg, colors: BTreeMap::new(), title: None, status: None,
            #[cfg(test)] panic_next: false }
    }
    /// Window title announced by the program (the single owner of this state).
    pub fn title(&self) -> Option<&str> { self.title.as_deref() }
    /// Last stream status announced by the program (the single owner of this state).
    pub fn status(&self) -> Option<&StreamStatus> { self.status.as_ref() }
    /// Size of the screen the core follows (the view's size, or the last one set).
    pub fn size(&self) -> &Resize { &self.size }
    /// Bytes that recreate this core's state in an empty core of the same size, in pieces.
    pub fn snapshot(&self) -> Vec<Vec<u8>> { crate::snapshot::snapshot(&self.term) }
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
        let (term, parser, rx) = Self::terminal(&self.size, self.scrollback);
        self.term = term;
        self.parser = parser;
        self.rx = rx;
        self.osc = Osc7501Scanner::default();
        self.version_prefix.clear();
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
                    let key = if index == 257 { "background" } else { "foreground" };
                    let fallback = if index == 257 { &self.bg } else { &self.fg };
                    let color = self.colors.get(key).unwrap_or(fallback);
                    actions.push(Action::Pty(formatter(rgb(color)).into_bytes()));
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
                Event::Bell => actions.push(Action::Bell),
                _ => (),
            }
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
            let osc = self.osc.push(&[b]).pop();
            let version = self.version_byte(b);
            if osc.is_some() || version {
                self.advance(&bytes[start..=i], &mut actions);
                if let Some(found) = osc {
                    match parse_osc7501(&found.payload) {
                        Some(ParsedOsc7501::Query) => actions.push(Action::Pty(osc7501_query_reply().to_vec())),
                        Some(ParsedOsc7501::Status(status)) if self.status.as_ref() != Some(&status) => {
                            let previous = self.status.replace(status.clone()).map(|s| s.state);
                            actions.push(Action::Status { status, previous });
                        }
                        _ => (),
                    }
                }
                if version { actions.push(Action::Pty(format!("\x1bP>|rustam {}\x1b\\", env!("CARGO_PKG_VERSION")).into_bytes())); }
                start = i + 1;
            }
        }
        self.advance(&bytes[start..], &mut actions);
        actions
    }
    fn version_byte(&mut self, b: u8) -> bool {
        const A: &[u8] = b"\x1b[>0q";
        const B: &[u8] = b"\x1b[>q";
        self.version_prefix.push(b);
        while !A.starts_with(&self.version_prefix) && !B.starts_with(&self.version_prefix) {
            self.version_prefix.remove(0);
        }
        let found = self.version_prefix == A || self.version_prefix == B;
        if found { self.version_prefix.clear(); }
        found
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
        let grid = self.term.grid();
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
        }).collect()
    }
    /// The cell of the program's cursor as (row, column) of the screen: Claude Code draws its caret there.
    pub fn cursor_cell(&self) -> Option<(usize, usize)> {
        let point = self.term.grid().cursor.point;
        usize::try_from(point.line.0).ok().filter(|row| *row < self.term.grid().screen_lines()).map(|row| (row, point.column.0))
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
    #[test]
    fn panic_resets_term() {
        let mut c = core();
        c.panic_next = true;
        let actions = c.feed(b"hello");
        assert!(actions.iter().any(|a| matches!(a, Action::Reset)));
        assert!(c.term.grid().display_iter().next().is_some());
    }
}
