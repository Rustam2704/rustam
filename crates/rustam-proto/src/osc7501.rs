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

/// Feed terminal output before asking the terminal core for its own replies.
#[derive(Default)]
pub struct Osc7501Scanner {
    prefix: usize,
    in_body: bool,
    st_escape: bool,
    payload: Vec<u8>,
}

impl Osc7501Scanner {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Found> {
        const PREFIX: &[u8] = b"\x1b]7501;";
        let mut found = Vec::new();
        for (index, &byte) in chunk.iter().enumerate() {
            if !self.in_body {
                if byte == PREFIX[self.prefix] {
                    self.prefix += 1;
                    if self.prefix == PREFIX.len() {
                        self.prefix = 0;
                        self.in_body = true;
                        self.payload.clear();
                    }
                } else {
                    self.prefix = usize::from(byte == PREFIX[0]);
                }
                continue;
            }
            if self.st_escape {
                self.st_escape = false;
                if byte == b'\\' {
                    found.push(Found {
                        offset_after: index + 1,
                        payload: String::from_utf8_lossy(&self.payload).into_owned(),
                    });
                    self.in_body = false;
                    continue;
                }
                self.payload.push(0x1b);
            }
            match byte {
                0x07 => {
                    found.push(Found {
                        offset_after: index + 1,
                        payload: String::from_utf8_lossy(&self.payload).into_owned(),
                    });
                    self.in_body = false;
                }
                0x1b => self.st_escape = true,
                _ => self.payload.push(byte),
            }
        }
        found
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
        for sequence in [
            b"\x1b]7501;state=clear\x07".as_slice(),
            b"\x1b]7501;state=clear\x1b\\".as_slice(),
        ] {
            for split in 0..=sequence.len() {
                let mut scanner = Osc7501Scanner::default();
                assert_eq!(
                    scanner.push(&sequence[..split]).len(),
                    usize::from(split == sequence.len())
                );
                let result = scanner.push(&sequence[split..]);
                if split < sequence.len() {
                    assert_eq!(
                        result,
                        [Found {
                            offset_after: sequence.len() - split,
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
}
