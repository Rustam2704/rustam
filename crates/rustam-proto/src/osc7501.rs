use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamState {
    Working,
    Done,
    Idle,
    Blocked,
    Error,
    Clear,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamStatus {
    pub state: StreamState,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub progress: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub msg: Option<String>,
    #[serde(default)]
    pub extra: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedOsc7501 {
    Query,
    Status(StreamStatus),
}

pub fn osc7501_query_reply() -> &'static [u8] {
    b"\x1b]7501;?\x07"
}

pub fn parse_osc7501(payload: &str) -> Option<ParsedOsc7501> {
    if payload == "?" {
        return Some(ParsedOsc7501::Query);
    }
    let mut status = StreamStatus {
        state: StreamState::Other(String::new()),
        kind: None,
        app: None,
        id: None,
        progress: None,
        title: None,
        msg: None,
        extra: BTreeMap::new(),
    };
    let mut saw_state = false;
    for field in payload.split(':') {
        let (key, value) = field.split_once('=')?;
        match key {
            "state" => {
                saw_state = true;
                status.state = match value {
                    "working" => StreamState::Working,
                    "done" => StreamState::Done,
                    "idle" => StreamState::Idle,
                    "blocked" => StreamState::Blocked,
                    "error" => StreamState::Error,
                    "clear" => StreamState::Clear,
                    _ => StreamState::Other(value.into()),
                };
            }
            "kind" => status.kind = Some(value.into()),
            "app" => status.app = Some(value.into()),
            "id" => status.id = Some(value.into()),
            "progress" => status.progress = Some(value.into()),
            "title" | "msg" => {
                if let Some(decoded) = decode_base64(value).and_then(|b| String::from_utf8(b).ok())
                {
                    if key == "title" {
                        status.title = Some(decoded);
                    } else {
                        status.msg = Some(decoded);
                    }
                } else {
                    status.extra.insert(key.into(), value.into());
                }
            }
            _ => {
                status.extra.insert(key.into(), value.into());
            }
        }
    }
    saw_state.then_some(ParsedOsc7501::Status(status))
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut bits = 0u32;
    let mut count = 0u8;
    let mut padding = false;
    for (index, &byte) in bytes.iter().enumerate() {
        if byte == b'=' {
            padding = true;
            if index < bytes.len().saturating_sub(2) || !bytes.len().is_multiple_of(4) {
                return None;
            }
            continue;
        }
        if padding {
            return None;
        }
        let digit = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(digit);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    if bits != 0 || (padding && bytes.len() / 4 * 3 - out.len() > 2) {
        return None;
    }
    Some(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub offset_after: usize,
    pub payload: String,
}

/// A sequence the scanner saw end at a byte; the terminal core's parser ends it at the same byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hit {
    /// An `OSC 7501` ended; its body after `7501;`.
    Osc7501(String),
    /// XTVERSION (`CSI > q`, `CSI > 0 q`) was dispatched.
    Version,
}

/// The longest `OSC 7501` body kept; a longer one is dropped whole (the terminal core still gets every byte).
pub const OSC7501_MAX_BODY: usize = 4096;
const OSC_PREFIX: &[u8] = b"7501;";
/// CSI parameter and intermediate bytes kept: one more than the longest XTVERSION (`>0`), so a longer one never matches.
const CSI_KEEP: usize = 3;

/// The parser states of vte (`vte-0.15.0/src/lib.rs`) that decide where a sequence begins and ends.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    Csi,
    DcsEntry,
    DcsParam,
    DcsIntermediate,
    DcsPassthrough,
    /// DCS ignore and SOS/PM/APC strings: only CAN, SUB and ESC leave them.
    Ignore,
    Osc,
}

/// Feed terminal output before asking the terminal core for its own replies. The scanner follows the same state
/// machine as the core's parser (vte), so an `OSC 7501` ends where vte ends any OSC (BEL, CAN, SUB or ESC), and
/// XTVERSION is seen only as a real CSI, never inside an OSC, DCS or APC string. It only watches: every byte still
/// goes to the core.
#[derive(Default)]
pub struct Osc7501Scanner {
    state: State,
    csi: Vec<u8>,
    /// The OSC's bytes while they can still be an `OSC 7501` that fits `OSC7501_MAX_BODY`.
    osc: Vec<u8>,
    osc_dropped: bool,
}

impl Osc7501Scanner {
    /// One byte of output: the sequence that ends at it, if it is one the scanner reports.
    pub fn byte(&mut self, byte: u8) -> Option<Hit> {
        match (self.state, byte) {
            (State::Osc, 0x07 | 0x18 | 0x1a | 0x1b) => {
                self.state = if byte == 0x1b { State::Escape } else { State::Ground };
                return self.osc_end();
            }
            (State::Osc, 0x00..=0x1f) => {}
            (State::Osc, _) => self.osc_put(byte),
            (State::Ground, 0x1b) => self.state = State::Escape,
            (State::Ground, _) => {}
            // vte's `anywhere`: CAN and SUB go to ground, ESC starts a new escape, from every other state.
            (_, 0x18 | 0x1a) => self.state = State::Ground,
            (_, 0x1b) => self.state = State::Escape,
            (State::Escape, _) => {
                self.state = match byte {
                    0x20..=0x2f => State::EscapeIntermediate,
                    b'[' => {
                        self.csi.clear();
                        State::Csi
                    }
                    b']' => {
                        self.osc.clear();
                        self.osc_dropped = false;
                        State::Osc
                    }
                    b'P' => State::DcsEntry,
                    b'X' | b'^' | b'_' => State::Ignore,
                    0x30..=0x7e => State::Ground,
                    _ => State::Escape,
                }
            }
            (State::EscapeIntermediate, 0x30..=0x7e) => self.state = State::Ground,
            (State::EscapeIntermediate, _) => {}
            (State::Csi, 0x20..=0x3f) => {
                if self.csi.len() < CSI_KEEP {
                    self.csi.push(byte);
                }
            }
            (State::Csi, 0x40..=0x7e) => {
                self.state = State::Ground;
                if byte == b'q' && matches!(self.csi.as_slice(), b">" | b">0") {
                    return Some(Hit::Version);
                }
            }
            (State::Csi, _) => {}
            (State::DcsEntry | State::DcsParam | State::DcsIntermediate, 0x40..=0x7e) => {
                self.state = State::DcsPassthrough
            }
            (State::DcsEntry, 0x20..=0x2f) | (State::DcsParam, 0x20..=0x2f) => {
                self.state = State::DcsIntermediate
            }
            (State::DcsEntry, 0x30..=0x3f) => self.state = State::DcsParam,
            (State::DcsParam, 0x3c..=0x3f) | (State::DcsIntermediate, 0x30..=0x3f) => {
                self.state = State::Ignore
            }
            (State::DcsEntry | State::DcsParam | State::DcsIntermediate, _) => {}
            (State::DcsPassthrough, 0x9c) => self.state = State::Ground,
            (State::DcsPassthrough | State::Ignore, _) => {}
        }
        None
    }
    fn osc_put(&mut self, byte: u8) {
        if self.osc_dropped {
            return;
        }
        let len = self.osc.len();
        if (len < OSC_PREFIX.len() && OSC_PREFIX[len] != byte) || len >= OSC_PREFIX.len() + OSC7501_MAX_BODY {
            self.osc_dropped = true;
            self.osc.clear();
            return;
        }
        self.osc.push(byte);
    }
    fn osc_end(&mut self) -> Option<Hit> {
        let hit = (!self.osc_dropped && self.osc.len() >= OSC_PREFIX.len())
            .then(|| Hit::Osc7501(String::from_utf8_lossy(&self.osc[OSC_PREFIX.len()..]).into_owned()));
        self.osc.clear();
        self.osc_dropped = false;
        hit
    }
    /// The `OSC 7501` sequences that end in `chunk`, with the offset just past the byte that ends each.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Found> {
        chunk
            .iter()
            .enumerate()
            .filter_map(|(index, &byte)| match self.byte(byte) {
                Some(Hit::Osc7501(payload)) => Some(Found { offset_after: index + 1, payload }),
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn status_examples() {
        let ParsedOsc7501::Status(s) = parse_osc7501("state=working:app=codex").unwrap() else {
            panic!()
        };
        assert_eq!(s.state, StreamState::Working);
        assert_eq!(s.app.as_deref(), Some("codex"));
        let ParsedOsc7501::Status(s) =
            parse_osc7501("state=blocked:kind=permission:app=codex").unwrap()
        else {
            panic!()
        };
        assert_eq!(s.state, StreamState::Blocked);
        assert_eq!(s.kind.as_deref(), Some("permission"));
        let ParsedOsc7501::Status(s) = parse_osc7501("state=clear").unwrap() else {
            panic!()
        };
        assert_eq!(s.state, StreamState::Clear);
        assert_eq!(parse_osc7501("?"), Some(ParsedOsc7501::Query));
        let ParsedOsc7501::Status(s) =
            parse_osc7501("state=error:app=claude-code:title=SGk=:msg=@@:future=x").unwrap()
        else {
            panic!()
        };
        assert_eq!(s.title.as_deref(), Some("Hi"));
        assert_eq!(s.extra.get("msg").map(String::as_str), Some("@@"));
        assert_eq!(s.extra.get("future").map(String::as_str), Some("x"));
    }
    #[test]
    fn scanner_all_splits_and_terminators() {
        // vte ends the OSC at the terminator's first byte: BEL, or the ESC of `ESC \`.
        for (sequence, end) in [
            (b"\x1b]7501;state=clear\x07".as_slice(), 19),
            (b"\x1b]7501;state=clear\x1b\\".as_slice(), 19),
        ] {
            for split in 0..=sequence.len() {
                let mut scanner = Osc7501Scanner::default();
                assert_eq!(
                    scanner.push(&sequence[..split]).len(),
                    usize::from(split >= end)
                );
                let result = scanner.push(&sequence[split..]);
                if split < end {
                    assert_eq!(
                        result,
                        [Found {
                            offset_after: end - split,
                            payload: "state=clear".into()
                        }]
                    );
                }
            }
        }
        let mut scanner = Osc7501Scanner::default();
        assert!(
            scanner
                .push(b"\x1b]0;ignored\x07\x1b]7502;no\x07")
                .is_empty()
        );
        assert_eq!(
            scanner.push(b"\x1b]7501;?\x07"),
            [Found {
                offset_after: 9,
                payload: "?".into()
            }]
        );
        assert_eq!(osc7501_query_reply(), b"\x1b]7501;?\x07");
    }
    fn hits(bytes: &[u8]) -> Vec<Hit> {
        let mut scanner = Osc7501Scanner::default();
        bytes.iter().filter_map(|&b| scanner.byte(b)).collect()
    }
    #[test]
    fn an_unclosed_status_ends_where_vte_ends_it_and_does_not_swallow_the_next() {
        // The old scanner kept everything after an unclosed `ESC ] 7501;` as its body until a BEL or `ESC \`,
        // so the next status became part of it.
        assert_eq!(
            hits(b"\x1b]7501;state=working\x1b[0mtext\x1b]7501;state=idle\x07"),
            [Hit::Osc7501("state=working".into()), Hit::Osc7501("state=idle".into())]
        );
        assert_eq!(
            hits(b"\x1b]7501;state=idle\x18\x1b]7501;state=done\x1a"),
            [Hit::Osc7501("state=idle".into()), Hit::Osc7501("state=done".into())]
        );
        // C0 controls other than the terminators are ignored inside the OSC, as vte does.
        assert_eq!(hits(b"\x1b]7501;state=\nidle\x07"), [Hit::Osc7501("state=idle".into())]);
    }
    #[test]
    fn a_body_over_the_limit_is_dropped_and_other_oscs_are_not_kept() {
        let mut long = b"\x1b]7501;state=working:msg=".to_vec();
        long.extend(std::iter::repeat_n(b'x', OSC7501_MAX_BODY));
        long.extend(b"\x07\x1b]7501;state=idle\x07");
        assert_eq!(hits(&long), [Hit::Osc7501("state=idle".into())]);
        let mut scanner = Osc7501Scanner::default();
        let mut clip = b"\x1b]52;c;".to_vec();
        clip.extend(std::iter::repeat_n(b'A', 100_000));
        clip.push(0x07);
        assert!(clip.iter().all(|&b| scanner.byte(b).is_none()));
        assert!(scanner.osc.capacity() < 64, "a foreign OSC body is not stored");
    }
    #[test]
    fn version_is_a_real_csi_only() {
        assert_eq!(hits(b"\x1b[>q\x1b[>0q"), [Hit::Version, Hit::Version]);
        // vte executes a C0 control inside a CSI and still dispatches it; the old byte match missed this.
        assert_eq!(hits(b"\x1b[>\x070q"), [Hit::Version]);
        assert!(hits(b"\x1b[>1q\x1b[?>0q\x1b[ q").is_empty());
        // Inside an APC string the bytes `[>0q` are text, not a CSI.
        assert!(hits(b"\x1b_[>0q\x1b\\").is_empty());
        assert!(hits(b"\x1bP1$r[>0q\x1b\\").is_empty());
    }
}
