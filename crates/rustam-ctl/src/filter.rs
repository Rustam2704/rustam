//! Streaming escape-sequence filters of `attach`: one scanner, two sets of rules.
//!
//! * `OutputRules` strip from the session's output the requests the session process answers itself, so that
//!   the terminal `attach` runs in never answers them a second time, and the stream status that this terminal
//!   does not know. Everything else passes byte for byte.
//! * `StdinRules` keep the owner's keys, mouse and paste going to the program and drop what a foreign terminal
//!   sends back on its own (device reports, colour reports, version, sizes); focus reports become `Focus`
//!   messages and Ctrl-\ detaches.
//!
//! A sequence may be cut between two chunks at any byte: the scanner holds the unfinished part only while it
//! can still be a sequence the rules care about, and lets everything else through at once.

const ESC: u8 = 0x1b;
const HOLD_CAP: usize = 4096;
const CSI_CAP: usize = 64;
const ESC_CAP: usize = 8;

pub enum Verdict<E> {
    Keep,
    Drop,
    Event(E),
}

/// What to do with the body of a string sequence (OSC, DCS, APC...) seen so far.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Body {
    /// Still undecided: keep the bytes back.
    Hold,
    /// Not of interest: release what is held and let the rest through.
    Pass,
    /// To be dropped whole: forget what is held and the rest up to the terminator.
    Swallow,
}

pub trait Rules {
    type Event;
    fn ground(&mut self, _byte: u8) -> Verdict<Self::Event> { Verdict::Keep }
    /// `ESC` plus intermediates plus a final byte.
    fn esc(&mut self, _seq: &[u8]) -> Verdict<Self::Event> { Verdict::Keep }
    /// A whole `ESC [ ... final`.
    fn csi(&mut self, _seq: &[u8]) -> Verdict<Self::Event> { Verdict::Keep }
    /// `kind` is the byte after ESC (`]`, `P`, `X`, `^`, `_`), `prefix` the body so far.
    fn body(&mut self, _kind: u8, _prefix: &[u8]) -> Body { Body::Pass }
    /// A whole string sequence's body, terminator excluded.
    fn string(&mut self, _kind: u8, _body: &[u8]) -> Verdict<Self::Event> { Verdict::Keep }
    /// True when an ESC that is the last byte of a chunk is a whole key, not the start of a sequence: a
    /// terminal writes a sequence in one go, so only the Esc key leaves a lone ESC at the end of a read.
    fn lone_esc_at_end(&self) -> bool { false }
}

pub enum Piece<E> {
    Bytes(Vec<u8>),
    Event(E),
}

struct Out<E> {
    pieces: Vec<Piece<E>>,
    bytes: Vec<u8>,
}
impl<E> Out<E> {
    fn bytes(&mut self, bytes: &[u8]) { self.bytes.extend_from_slice(bytes) }
    fn event(&mut self, event: E) {
        self.flush();
        self.pieces.push(Piece::Event(event));
    }
    fn flush(&mut self) {
        if !self.bytes.is_empty() { self.pieces.push(Piece::Bytes(std::mem::take(&mut self.bytes))) }
    }
}

enum State {
    Ground,
    Esc,
    Csi,
    Str { kind: u8, mode: Body, esc: bool },
}

pub struct Scanner<R: Rules> {
    rules: R,
    state: State,
    raw: Vec<u8>,
    #[cfg(test)]
    pub dropped: Vec<Vec<u8>>,
    #[cfg(test)]
    swallow_log: Vec<u8>,
}

impl<R: Rules> Scanner<R> {
    pub fn new(rules: R) -> Self {
        Self { rules, state: State::Ground, raw: Vec::new(), #[cfg(test)] dropped: Vec::new(), #[cfg(test)] swallow_log: Vec::new() }
    }
    pub fn push(&mut self, input: &[u8]) -> Vec<Piece<R::Event>> {
        let mut out = Out { pieces: Vec::new(), bytes: Vec::new() };
        for &byte in input { self.step(byte, &mut out) }
        // The chunk ended on a lone ESC: under rules that read that as the Esc key it goes now, not with the
        // next key (which would turn Esc and then `j` into Alt+j).
        if matches!(self.state, State::Esc) && self.raw == [ESC] && self.rules.lone_esc_at_end() {
            let verdict = self.rules.ground(ESC);
            self.raw.clear();
            self.state = State::Ground;
            self.settle(verdict, &[ESC], &mut out);
        }
        out.flush();
        out.pieces
    }
    /// The stream ended: what is still held was never completed, so it passes unchanged. (`attach` itself
    /// drops it: a half sequence must not be left in the owner's terminal.)
    #[cfg(test)]
    pub fn finish(&mut self) -> Vec<u8> {
        self.state = State::Ground;
        std::mem::take(&mut self.raw)
    }
    fn settle(&mut self, verdict: Verdict<R::Event>, seq: &[u8], out: &mut Out<R::Event>) {
        match verdict {
            Verdict::Keep => out.bytes(seq),
            Verdict::Drop => {
                #[cfg(test)]
                self.dropped.push(seq.to_vec());
            }
            Verdict::Event(event) => out.event(event),
        }
    }
    /// Tests keep what was swallowed, to put it next to what was dropped whole.
    #[cfg_attr(not(test), allow(unused_variables))]
    fn log_swallowed(&mut self, bytes: &[u8]) {
        #[cfg(test)]
        self.swallow_log.extend_from_slice(bytes);
    }
    #[cfg_attr(not(test), allow(unused_variables))]
    fn end_swallowed(&mut self, unlog: usize) {
        #[cfg(test)]
        {
            let keep = self.swallow_log.len() - unlog;
            self.swallow_log.truncate(keep);
            self.dropped.push(std::mem::take(&mut self.swallow_log));
        }
    }
    fn release(&mut self, out: &mut Out<R::Event>) {
        out.bytes(&self.raw);
        self.raw.clear();
        self.state = State::Ground;
    }
    fn step(&mut self, b: u8, out: &mut Out<R::Event>) {
        match self.state {
            State::Ground => {
                if b == ESC {
                    self.raw.clear();
                    self.raw.push(b);
                    self.state = State::Esc;
                } else {
                    let verdict = self.rules.ground(b);
                    self.settle(verdict, &[b], out);
                }
            }
            State::Esc => match b {
                b'[' => { self.raw.push(b); self.state = State::Csi }
                b']' | b'P' | b'X' | b'^' | b'_' => {
                    self.raw.push(b);
                    let mode = self.rules.body(b, &[]);
                    match mode {
                        Body::Hold => {}
                        Body::Pass => { self.release(out); }
                        Body::Swallow => { let held = std::mem::take(&mut self.raw); self.log_swallowed(&held) }
                    }
                    self.state = State::Str { kind: b, mode, esc: false };
                }
                0x20..=0x2f => {
                    self.raw.push(b);
                    if self.raw.len() > ESC_CAP { self.release(out) }
                }
                0x30..=0x7e => {
                    self.raw.push(b);
                    let seq = std::mem::take(&mut self.raw);
                    let verdict = self.rules.esc(&seq);
                    self.settle(verdict, &seq, out);
                    self.state = State::Ground;
                }
                _ => { self.release(out); self.step(b, out) }
            },
            State::Csi => match b {
                0x20..=0x3f => {
                    self.raw.push(b);
                    if self.raw.len() > CSI_CAP { self.release(out) }
                }
                0x40..=0x7e => {
                    self.raw.push(b);
                    let seq = std::mem::take(&mut self.raw);
                    let verdict = self.rules.csi(&seq);
                    self.settle(verdict, &seq, out);
                    self.state = State::Ground;
                }
                _ => { self.release(out); self.step(b, out) }
            },
            State::Str { kind, mode, esc } => self.string_byte(kind, mode, esc, b, out),
        }
    }
    fn string_byte(&mut self, kind: u8, mode: Body, esc: bool, b: u8, out: &mut Out<R::Event>) {
        if esc {
            // The previous byte was ESC and is the last byte of `raw` (the only one unless the body is held).
            if b == b'\\' {
                self.raw.push(b);
                let raw = std::mem::take(&mut self.raw);
                match mode {
                    Body::Hold => {
                        let verdict = self.rules.string(kind, &raw[2..raw.len() - 2]);
                        self.settle(verdict, &raw, out);
                    }
                    Body::Pass => out.bytes(&raw),
                    Body::Swallow => { self.log_swallowed(&[b]); self.end_swallowed(0) }
                }
                self.state = State::Ground;
            } else {
                // Not a terminator: that ESC begins a new sequence and the unfinished string is abandoned.
                self.raw.pop();
                if mode == Body::Hold { out.bytes(&self.raw) }
                if mode == Body::Swallow { self.end_swallowed(1) }
                self.raw.clear();
                self.raw.push(ESC);
                self.state = State::Esc;
                self.step(b, out);
            }
            return;
        }
        let terminator = b == 0x07 && kind == b']';
        match b {
            ESC => {
                self.raw.push(b);
                if mode == Body::Swallow { self.log_swallowed(&[b]) }
                self.state = State::Str { kind, mode, esc: true };
            }
            _ if terminator => {
                match mode {
                    Body::Hold => {
                        self.raw.push(b);
                        let raw = std::mem::take(&mut self.raw);
                        let verdict = self.rules.string(kind, &raw[2..raw.len() - 1]);
                        self.settle(verdict, &raw, out);
                    }
                    Body::Pass => out.bytes(&[b]),
                    Body::Swallow => { self.log_swallowed(&[b]); self.end_swallowed(0) }
                }
                self.state = State::Ground;
            }
            0x18 | 0x1a => {
                // CAN and SUB cancel the string in a terminal; the bytes seen so far are not ours to change.
                if mode == Body::Hold { self.raw.push(b); self.release(out) } else if mode == Body::Pass { out.bytes(&[b]) } else { self.log_swallowed(&[b]); self.end_swallowed(0) }
                self.state = State::Ground;
            }
            _ => match mode {
                Body::Hold => {
                    self.raw.push(b);
                    let next = if self.raw.len() > HOLD_CAP { Body::Pass } else { self.rules.body(kind, &self.raw[2..]) };
                    match next {
                        Body::Hold => {}
                        Body::Pass => { self.release(out); self.state = State::Str { kind, mode: Body::Pass, esc: false } }
                        Body::Swallow => {
                            let held = std::mem::take(&mut self.raw);
                            self.log_swallowed(&held);
                            self.state = State::Str { kind, mode: Body::Swallow, esc: false };
                        }
                    }
                }
                Body::Pass => out.bytes(&[b]),
                Body::Swallow => self.log_swallowed(&[b]),
            },
        }
    }
}

// ---------------------------------------------------------------------------------------------------------
// Parsing helpers.

struct Csi<'a> {
    marker: Option<u8>,
    params: &'a [u8],
    inter: &'a [u8],
    fin: u8,
}
fn parse_csi(seq: &[u8]) -> Option<Csi<'_>> {
    let (&fin, body) = seq.get(2..)?.split_last()?;
    let (marker, body) = match body.first() {
        Some(m @ (b'<' | b'=' | b'>' | b'?')) => (Some(*m), &body[1..]),
        _ => (None, body),
    };
    let split = body.iter().position(|b| !(0x30..=0x3b).contains(b)).unwrap_or(body.len());
    let (params, inter) = body.split_at(split);
    inter.iter().all(|b| (0x20..=0x2f).contains(b)).then_some(Csi { marker, params, inter, fin })
}
/// Numeric parameters; an empty one is `None`, an unreadable one is huge so that it matches nothing.
fn nums(params: &[u8]) -> Vec<Option<u32>> {
    params.split(|b| *b == b';').map(|p| {
        let digits = p.split(|b| *b == b':').next().unwrap_or(&[]);
        if digits.is_empty() { None } else { Some(std::str::from_utf8(digits).ok().and_then(|s| s.parse().ok()).unwrap_or(u32::MAX)) }
    }).collect()
}

// ---------------------------------------------------------------------------------------------------------
// Output towards the owner's own terminal.

/// Equal to the list of the session's answers (`rustam-session/src/core.rs`: `Core::feed` for OSC 7501 and
/// XTVERSION, `Core::events` on top of the vendored core for the rest): the requests that `OutputRules` cut
/// out, as the bytes a program sends and what the session answers. `OSC 7501 ; state=...` is not a request:
/// it is the program's status, unknown to a foreign terminal, and goes the same way. The tests run every
/// line of this table.
#[cfg(test)] // The rules are code (`OutputRules`); this table is the tests' list of what they must cut out.
pub const ANSWERED_BY_SESSION: &[(&str, &str)] = &[
    ("\x1b[c", "DA1"), ("\x1b[0c", "DA1"), ("\x1bZ", "DA1 (DECID)"),
    ("\x1b[>c", "DA2"), ("\x1b[>0c", "DA2"),
    ("\x1b[5n", "status"), ("\x1b[6n", "cursor position"),
    ("\x1b[?2026$p", "DECRQM private"), ("\x1b[?2004$p", "DECRQM private"), ("\x1b[4$p", "DECRQM"),
    ("\x1b[?u", "kitty keyboard flags"),
    ("\x1b[>q", "XTVERSION"), ("\x1b[>0q", "XTVERSION"),
    ("\x1b[14t", "text area, pixels"), ("\x1b[18t", "text area, cells"),
    ("\x1b]4;1;?\x07", "palette colour"), ("\x1b]4;1;?\x1b\\", "palette colour"), ("\x1b]4;1;?;2;?\x07", "palette colours"),
    ("\x1b]10;?\x07", "foreground"), ("\x1b]11;?\x1b\\", "background"), ("\x1b]12;?\x07", "cursor colour"),
    ("\x1b]52;c;?\x07", "clipboard read"), ("\x1b]52;;?\x1b\\", "clipboard read"), ("\x1b]52;pc;?\x07", "clipboard read"),
    ("\x1b]7501;?\x07", "status query"),
    ("\x1b]7501;state=working:app=codex\x07", "status, not answered, not written"),
];

#[derive(Default)]
pub struct OutputRules;

fn osc_body(prefix: &[u8]) -> Body {
    const NUMBERS: [&[u8]; 6] = [b"4", b"10", b"11", b"12", b"52", b"7501"];
    let Some(at) = prefix.iter().position(|b| *b == b';') else {
        return if NUMBERS.iter().any(|n| n.starts_with(prefix)) { Body::Hold } else { Body::Pass };
    };
    let (number, rest) = (&prefix[..at], &prefix[at + 1..]);
    match number {
        b"7501" => Body::Swallow,
        b"4" => Body::Hold,
        b"10" | b"11" | b"12" => if b"?".starts_with(rest) { Body::Hold } else { Body::Pass },
        b"52" => match rest.iter().position(|b| *b == b';') {
            None => if rest.len() <= 8 { Body::Hold } else { Body::Pass },
            Some(i) => if b"?".starts_with(&rest[i + 1..]) { Body::Hold } else { Body::Pass },
        },
        _ => Body::Pass,
    }
}
fn osc_is_query(body: &[u8]) -> bool {
    let parts: Vec<&[u8]> = body.split(|b| *b == b';').collect();
    match parts[0] {
        b"7501" => true,
        b"4" => parts.len() >= 3 && parts[1..].chunks(2).any(|pair| pair.len() == 2 && pair[1] == b"?"),
        b"10" | b"11" | b"12" => parts.len() == 2 && parts[1] == b"?",
        b"52" => parts.len() == 3 && parts[2] == b"?",
        _ => false,
    }
}

impl Rules for OutputRules {
    type Event = ();
    fn esc(&mut self, seq: &[u8]) -> Verdict<()> {
        if seq == b"\x1bZ" { Verdict::Drop } else { Verdict::Keep }
    }
    fn csi(&mut self, seq: &[u8]) -> Verdict<()> {
        let Some(c) = parse_csi(seq) else { return Verdict::Keep };
        let first = nums(c.params).first().copied().flatten();
        let query = match (c.fin, c.marker, c.inter) {
            (b'c', None | Some(b'>'), []) => true,
            (b'n', None, []) => matches!(first.unwrap_or(0), 5 | 6),
            (b'p', None | Some(b'?'), [b'$']) => true,
            (b'u', Some(b'?'), []) => true,
            (b'q', Some(b'>'), []) => c.params.is_empty() || c.params == b"0",
            (b't', None, []) => matches!(first.unwrap_or(1), 14 | 18),
            _ => false,
        };
        if query { Verdict::Drop } else { Verdict::Keep }
    }
    fn body(&mut self, kind: u8, prefix: &[u8]) -> Body {
        if kind == b']' { osc_body(prefix) } else { Body::Pass }
    }
    fn string(&mut self, kind: u8, body: &[u8]) -> Verdict<()> {
        if kind == b']' && osc_is_query(body) { Verdict::Drop } else { Verdict::Keep }
    }
}

/// The filter of the output stream (snapshot and output share one, so a sequence may span them).
pub struct OutputFilter(Scanner<OutputRules>);
impl Default for OutputFilter {
    fn default() -> Self { Self(Scanner::new(OutputRules)) }
}
impl OutputFilter {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.0.push(bytes).into_iter().flat_map(|piece| match piece { Piece::Bytes(b) => b, Piece::Event(()) => Vec::new() }).collect()
    }
    #[cfg(test)]
    pub fn finish(&mut self) -> Vec<u8> { self.0.finish() }
}

// ---------------------------------------------------------------------------------------------------------
// Input from the owner's own terminal.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdinEvent {
    Focus(bool),
    Detach,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Input {
    Keys(Vec<u8>),
    Event(StdinEvent),
}

#[derive(Default)]
pub struct StdinRules { in_paste: bool }

impl Rules for StdinRules {
    type Event = StdinEvent;
    fn ground(&mut self, byte: u8) -> Verdict<StdinEvent> {
        if byte == 0x1c && !self.in_paste { Verdict::Event(StdinEvent::Detach) } else { Verdict::Keep }
    }
    fn csi(&mut self, seq: &[u8]) -> Verdict<StdinEvent> {
        if self.in_paste {
            if seq == b"\x1b[201~" { self.in_paste = false }
            return Verdict::Keep;
        }
        match seq {
            b"\x1b[200~" => { self.in_paste = true; return Verdict::Keep }
            b"\x1b[I" => return Verdict::Event(StdinEvent::Focus(true)),
            b"\x1b[O" => return Verdict::Event(StdinEvent::Focus(false)),
            _ => {}
        }
        let Some(c) = parse_csi(seq) else { return Verdict::Keep };
        let n = nums(c.params);
        let first = n.first().copied().flatten();
        let drop = match (c.fin, c.marker, c.inter) {
            // DA replies.
            (b'c', Some(b'?' | b'>' | b'='), _) => true,
            // Cursor position reports; `CSI 1 ; m R` with a small m is Shift/Ctrl/Alt+F3 and stays.
            (b'R', Some(b'?'), _) => true,
            (b'R', None, []) if n.len() == 2 => !(first == Some(1) && n[1].is_some_and(|m| (2..=16).contains(&m))),
            // Status reports, DECRPM, kitty flags report, size reports.
            (b'n', _, _) => true,
            (b'y', _, [b'$']) => true,
            (b'u', Some(b'?'), _) => true,
            (b't', None, []) => matches!(first, Some(4 | 6 | 8)),
            // Ctrl-\ as the kitty keyboard protocol sends it (press or repeat, not release).
            (b'u', None, []) if first == Some(92) => {
                let mods = c.params.split(|b| *b == b';').nth(1).unwrap_or(&[]);
                if matches!(mods, b"5" | b"5:1" | b"5:2") { return Verdict::Event(StdinEvent::Detach) }
                false
            }
            _ => false,
        };
        if drop { Verdict::Drop } else { Verdict::Keep }
    }
    fn body(&mut self, kind: u8, prefix: &[u8]) -> Body {
        if self.in_paste { return Body::Pass }
        match kind {
            b']' => match prefix.iter().position(|b| *b == b';') {
                None => if prefix.len() > 5 { Body::Pass } else { Body::Hold },
                Some(at) if matches!(&prefix[..at], b"4" | b"10" | b"11" | b"12" | b"52" | b"7501") => Body::Swallow,
                Some(_) => Body::Pass,
            },
            // A keyboard never sends a device control string: it is a reply (XTVERSION, DECRQSS).
            b'P' => Body::Swallow,
            _ => Body::Pass,
        }
    }
    fn string(&mut self, kind: u8, body: &[u8]) -> Verdict<StdinEvent> {
        let number = body.split(|b| *b == b';').next().unwrap_or(&[]);
        if kind == b']' && matches!(number, b"4" | b"10" | b"11" | b"12" | b"52" | b"7501") { Verdict::Drop } else { Verdict::Keep }
    }
    /// Not inside a paste: a big paste may be read in pieces, one of which ends on the ESC of `ESC [ 201 ~`.
    fn lone_esc_at_end(&self) -> bool { !self.in_paste }
}

pub struct StdinFilter(Scanner<StdinRules>);
impl Default for StdinFilter {
    fn default() -> Self { Self(Scanner::new(StdinRules::default())) }
}
impl StdinFilter {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Input> {
        self.0.push(bytes).into_iter().map(|piece| match piece { Piece::Bytes(b) => Input::Keys(b), Piece::Event(e) => Input::Event(e) }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out_all(chunks: &[&[u8]]) -> Vec<u8> {
        let mut filter = OutputFilter::default();
        let mut result = Vec::new();
        for chunk in chunks { result.extend(filter.push(chunk)) }
        result.extend(filter.finish());
        result
    }
    /// The same input cut at every position gives the same result as the whole input.
    fn out_every_cut(input: &[u8]) -> Vec<u8> {
        let whole = out_all(&[input]);
        for cut in 0..=input.len() {
            assert_eq!(out_all(&[&input[..cut], &input[cut..]]), whole, "cut {cut} of {input:?}");
        }
        let singles: Vec<&[u8]> = input.chunks(1).collect();
        assert_eq!(out_all(&singles), whole, "byte by byte {input:?}");
        whole
    }

    fn queries() -> Vec<Vec<u8>> {
        let mut all: Vec<Vec<u8>> = ANSWERED_BY_SESSION.iter().map(|(bytes, _)| bytes.as_bytes().to_vec()).collect();
        let mut long = b"\x1b]7501;state=idle:app=claude:title=".to_vec();
        long.extend(std::iter::repeat_n(b'x', 3000));
        long.extend_from_slice(b"\x1b\\");
        all.push(long);
        all
    }

    #[test]
    fn every_query_is_cut_out_whole_and_when_torn_anywhere() {
        let queries = queries();
        for query in &queries {
            let mut input = b"before ".to_vec();
            input.extend_from_slice(query);
            input.extend_from_slice(b" after");
            assert_eq!(out_every_cut(&input), b"before  after", "{:?}", String::from_utf8_lossy(query));
        }
        // Several in a row, with ordinary text between them.
        let all: Vec<u8> = queries.iter().flat_map(|q| [b"x".as_slice(), q].concat()).collect();
        assert_eq!(out_all(&[&all]), vec![b'x'; queries.len()]);
    }

    #[test]
    fn ordinary_output_passes_byte_for_byte() {
        let samples: &[&[u8]] = &[
            b"\x1b[1;32mgreen\x1b[0m \x1b[38;2;10;20;30mtrue\x1b[48;5;100m\x1b[39;49m",
            b"\x1b]8;;https://example.org/a?b=1\x1b\\link\x1b]8;;\x1b\\ \x1b]8;id=1;file:///tmp/x\x07t\x1b]8;;\x07",
            b"\x1b]0;title\x07\x1b]2;window title\x1b\\\x1b]1;icon\x07",
            b"\x1b[?2026h frame \x1b[?2026l",
            b"\x1b[?1049h\x1b[?25l\x1b[?2004h\x1b[?1004h\x1b[>1u\x1b[<u\x1b[=5;1u\x1b[?1;2c",
            b"\x1b[2J\x1b[H\x1b[10;20H\x1b[K\x1b[3 q\x1b(B\x1b)0\x1b7\x1b8\x1b=\x1b>",
            b"\x1b]52;c;aGVsbG8=\x07 \x1b]4;1;rgb:ff/00/00\x07 \x1b]10;rgb:ff/ff/ff\x07 \x1b]11;#000000\x07",
            b"\x1b_Gf=100,a=T;AAAA\x1b\\ \x1bPq#0;2;0;0;0\x1b\\ \x1b]133;A\x07",
            "кириллица \u{1f600} 日本語 \x1b[31mred\x1b[m\r\n".as_bytes(),
            b"\x1b[6;10H \x1b[200~ \x1b[?6n \x1b[1;1R \x1b[>4;2m \x1b[16t \x1b[22t \x1b[0 q \x1b[?1004l",
            b"lone \x1b at the end \x1b[",
            b"\x1b]52;c;",
            b"\x1b[1;2;3;4;5;6;7;8;9;10;11;12;13;14;15;16;17;18;19;20;21;22;23;24;25;26;27;28;29;30;31;32;33;34m",
        ];
        for sample in samples {
            assert_eq!(out_every_cut(sample), *sample, "{:?}", String::from_utf8_lossy(sample));
        }
        // A big clipboard write is not held back.
        let mut big = b"\x1b]52;c;".to_vec();
        big.extend(std::iter::repeat_n(b'A', 100_000));
        big.push(7);
        assert_eq!(out_all(&[&big[..50_000], &big[50_000..]]), big);
        // An interrupted string: the ESC begins a new sequence, the query after it is still cut.
        assert_eq!(out_all(&[b"\x1b]11;\x1b[cx"]), b"\x1b]11;x");
    }

    #[test]
    fn the_recorded_claude_code_stream_loses_only_requests() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../rustam-session/tests/data/rec-cc-inline.bin");
        let recording = std::fs::read(path).unwrap_or_else(|e| panic!("the recording {path}: {e}"));
        let run = |chunk: usize| {
            let mut scanner = Scanner::new(OutputRules);
            let mut out = Vec::new();
            for part in recording.chunks(chunk) {
                for piece in scanner.push(part) { if let Piece::Bytes(b) = piece { out.extend(b) } }
            }
            out.extend(scanner.finish());
            (out, scanner.dropped)
        };
        let (out, dropped) = run(recording.len());
        assert!(!dropped.is_empty(), "the recording has requests");
        eprintln!("recording: {} bytes, {} removed: {:?}", recording.len(), dropped.len(),
            dropped.iter().map(|d| String::from_utf8_lossy(d).into_owned()).collect::<Vec<_>>());
        assert_eq!(out.len() + dropped.iter().map(Vec::len).sum::<usize>(), recording.len());
        for seq in &dropped { assert_eq!(seq[0], ESC) }
        // Every dropped piece is one of the listed shapes; nothing of the list is left; the filter is stable.
        let again = out_all(&[&out]);
        assert_eq!(again, out);
        // The rest equals the original minus exactly the removed pieces, in order.
        let mut rest = recording.as_slice();
        let mut rebuilt = Vec::new();
        for seq in &dropped {
            let at = rest.windows(seq.len()).position(|w| w == seq.as_slice()).expect("removed piece is in the original");
            rebuilt.extend_from_slice(&rest[..at]);
            rest = &rest[at + seq.len()..];
        }
        rebuilt.extend_from_slice(rest);
        assert_eq!(rebuilt, out);
        for chunk in [1, 3, 7, 64, 1000] { assert_eq!(run(chunk).0, out, "chunk {chunk}"); }
    }

    fn stdin_all(chunks: &[&[u8]]) -> Vec<Input> {
        let mut filter = StdinFilter::default();
        let mut result = Vec::new();
        for chunk in chunks { result.extend(filter.push(chunk)) }
        // Neighbouring key chunks are one run of keys.
        let mut merged: Vec<Input> = Vec::new();
        for input in result {
            match (merged.last_mut(), input) {
                (Some(Input::Keys(last)), Input::Keys(next)) => last.extend(next),
                (_, other) => merged.push(other),
            }
        }
        merged
    }
    fn keys(bytes: &[u8]) -> Vec<Input> { if bytes.is_empty() { vec![] } else { vec![Input::Keys(bytes.to_vec())] } }

    #[test]
    fn a_foreign_terminals_replies_do_not_reach_the_program() {
        let replies: &[&[u8]] = &[
            b"\x1b[?62;22c", b"\x1b[>1;4000;0c", b"\x1b[0n", b"\x1b[24;80R", b"\x1b[1;1R", b"\x1b[?24;80R", b"\x1b[?2026;2$y", b"\x1b[4;1;2$y",
            b"\x1b[?0u", b"\x1b[?31u", b"\x1b[4;800;1000t", b"\x1b[8;53;138t", b"\x1b[6;20;10t",
            b"\x1b]4;1;rgb:ffff/0000/0000\x07", b"\x1b]10;rgb:cdcd/d6d6/f4f4\x1b\\", b"\x1b]11;rgb:1e1e/1e1e/2e2e\x07",
            b"\x1b]12;rgb:ffff/ffff/ffff\x07", b"\x1b]52;c;aGVsbG8=\x07", b"\x1b]7501;state=idle\x07",
            b"\x1bP>|kitty(0.40.0)\x1b\\", b"\x1bP1$r0m\x1b\\",
        ];
        for reply in replies {
            let mut input = b"ab".to_vec();
            input.extend_from_slice(reply);
            input.extend_from_slice(b"cd");
            for cut in 0..=input.len() {
                // A reply torn right after its first ESC is a lone ESC at the end of a read, the Esc key
                // (`a_lone_esc_at_the_end_of_a_read_is_the_esc_key`): a terminal writes a reply in one go.
                if cut == 3 { continue }
                assert_eq!(stdin_all(&[&input[..cut], &input[cut..]]), keys(b"abcd"), "cut {cut} {:?}", String::from_utf8_lossy(reply));
            }
        }
    }

    #[test]
    fn keys_mouse_and_paste_go_through() {
        let samples: &[&[u8]] = &[
            b"hello \xd0\xbf\xd1\x80\xd0\xb8\xd0\xb2\xd0\xb5\xd1\x82 \r\x7f\t",
            b"\x1b[A\x1b[B\x1b[1;5C\x1b[1;2D\x1bOP\x1bOQ\x1b[15~\x1b[3;5~\x1b[H\x1b[F",
            b"\x1b[<0;10;5M\x1b[<0;10;5m\x1b[<64;1;1M\x1b[M !!",
            b"\x1b[97;5u\x1b[13;2u\x1b[27u\x1b[1;5R\x1b[1;2R\x1b[R\x1b\x1bx",
            b"\x1b[200~line1\nline2 \x1b[I \x1b[O \x1c \x1b[0n \x1b]11;rgb:1/2/3\x07\x1b[201~",
        ];
        for sample in samples {
            for cut in 0..=sample.len() {
                // Torn after the ESC of the paste start, the ESC is the Esc key and no paste begins.
                if sample[cut..].starts_with(b"[200~") { continue }
                assert_eq!(stdin_all(&[&sample[..cut], &sample[cut..]]), keys(sample), "cut {cut} {:?}", String::from_utf8_lossy(sample));
            }
        }
    }

    #[test]
    fn focus_and_detach_are_events_not_input() {
        assert_eq!(stdin_all(&[b"a\x1b[Ib\x1b[Oc"]), vec![
            Input::Keys(b"a".to_vec()), Input::Event(StdinEvent::Focus(true)),
            Input::Keys(b"b".to_vec()), Input::Event(StdinEvent::Focus(false)), Input::Keys(b"c".to_vec())]);
        assert_eq!(stdin_all(&[b"ab\x1c"]), vec![Input::Keys(b"ab".to_vec()), Input::Event(StdinEvent::Detach)]);
        assert_eq!(stdin_all(&[b"\x1b[92;5u"]), vec![Input::Event(StdinEvent::Detach)]);
        assert_eq!(stdin_all(&[b"\x1b[92;5:1u"]), vec![Input::Event(StdinEvent::Detach)]);
        assert_eq!(stdin_all(&[b"\x1b[92;5:3u"]), keys(b"\x1b[92;5:3u"));
        assert_eq!(stdin_all(&[b"\x1b[92;1u"]), keys(b"\x1b[92;1u"));
        for cut in [0, 2, 3, 4] {
            assert_eq!(stdin_all(&[&b"\x1b[92;5u"[..cut], &b"\x1b[92;5u"[cut..]]), vec![Input::Event(StdinEvent::Detach)]);
        }
    }

    /// Every chunk's pieces separately, not merged: to see what goes to the program at once.
    fn stdin_each(chunks: &[&[u8]]) -> Vec<Vec<Input>> {
        let mut filter = StdinFilter::default();
        chunks.iter().map(|chunk| filter.push(chunk)).collect()
    }

    #[test]
    fn a_lone_esc_at_the_end_of_a_read_is_the_esc_key() {
        // The Esc key alone goes at once, not with the next key.
        assert_eq!(stdin_each(&[b"\x1b"]), vec![keys(b"\x1b")]);
        assert_eq!(stdin_each(&[b"\x1b", b"j"]), vec![keys(b"\x1b"), keys(b"j")]);
        assert_eq!(stdin_each(&[b"ab\x1b", b"j"]), vec![keys(b"ab\x1b"), keys(b"j")]);
        // Esc twice, or Esc after a whole sequence, in one read.
        assert_eq!(stdin_each(&[b"\x1b\x1b"]), vec![keys(b"\x1b\x1b")]);
        assert_eq!(stdin_each(&[b"\x1b[A\x1b"]), vec![keys(b"\x1b[A\x1b")]);
        // ESC followed by `j` in the same read is Alt+j, one key.
        let mut alt = StdinFilter::default();
        let pieces = alt.push(b"\x1bj");
        assert_eq!(pieces, keys(b"\x1bj"));
        assert_eq!(alt.0.raw, b"", "nothing is held");
        // Inside a bracketed paste a read that ends on ESC is not the Esc key: the paste may go on, or end
        // with the ESC of `ESC [ 201 ~`, and the terminal-side state must see the end of the paste.
        let mut paste = StdinFilter::default();
        assert_eq!(paste.push(b"\x1b[200~text\x1b"), keys(b"\x1b[200~text"));
        assert_eq!(paste.push(b"[201~\x1c"), vec![Input::Keys(b"\x1b[201~".to_vec()), Input::Event(StdinEvent::Detach)]);
        let mut inside = StdinFilter::default();
        assert_eq!(inside.push(b"\x1b[200~a\x1b"), keys(b"\x1b[200~a"));
        assert_eq!(inside.push(b"[0n b\x1b[201~"), keys(b"\x1b[0n b\x1b[201~"), "the ESC stays part of the paste");
        // After the paste ended in this read, a last ESC is the Esc key again.
        assert_eq!(stdin_each(&[b"\x1b[200~x\x1b[201~\x1b"]), vec![keys(b"\x1b[200~x\x1b[201~\x1b")]);
        // The output side keeps holding: a program's sequence may be cut anywhere by a pipe.
        let mut output = OutputFilter::default();
        assert_eq!(output.push(b"x\x1b"), b"x");
        assert_eq!(output.push(b"[c"), b"");
    }
}
