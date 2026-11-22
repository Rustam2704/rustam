use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;

/// The user's journal: where `main` sends the records when the command line names no other receiver.
pub const SYSTEM: &str = "/run/systemd/journal/socket";

/// Where the records go. The receiver is chosen by whoever creates the journal: the session's command line
/// (`--journal`, else `SYSTEM`) for the real process, a list in memory for a test inside this process.
pub enum To {
    /// A datagram socket that takes journal native-protocol records (the systemd journal, or one a test binds).
    Socket(PathBuf),
    #[cfg(test)]
    Memory(std::rc::Rc<std::cell::RefCell<Vec<Vec<u8>>>>),
}

pub struct Journal {
    id: String,
    to: To,
    /// The sending end for `To::Socket`; `None` when it could not be made (the records are then dropped).
    socket: Option<UnixDatagram>,
}

impl Journal {
    pub fn new(id: String, to: To) -> Self {
        let socket = matches!(to, To::Socket(_)).then(UnixDatagram::unbound).and_then(Result::ok).and_then(|socket| {
            socket.set_nonblocking(true).ok()?;
            Some(socket)
        });
        Self { id, to, socket }
    }

    pub fn record(&self, event: &str, message: &str, fields: &[(&str, String)]) {
        let datagram = datagram(&self.id, event, message, fields);
        match &self.to {
            // The journal is best effort. Never wait for its receive buffer.
            To::Socket(path) => if let Some(socket) = &self.socket { let _ = socket.send_to(&datagram, path); },
            #[cfg(test)]
            To::Memory(records) => records.borrow_mut().push(datagram),
        }
    }
}

fn field(out: &mut Vec<u8>, name: &str, value: &str) {
    if value.contains('\n') {
        out.extend_from_slice(name.as_bytes());
        out.push(b'\n');
        out.extend_from_slice(&(value.len() as u64).to_le_bytes());
        out.extend_from_slice(value.as_bytes());
        out.push(b'\n');
    } else {
        out.extend_from_slice(name.as_bytes());
        out.push(b'=');
        out.extend_from_slice(value.as_bytes());
        out.push(b'\n');
    }
}

fn datagram(id: &str, event: &str, message: &str, fields: &[(&str, String)]) -> Vec<u8> {
    let mut out = Vec::new();
    field(&mut out, "MESSAGE", message);
    field(&mut out, "PRIORITY", "6");
    field(&mut out, "SYSLOG_IDENTIFIER", "rustam-session");
    field(&mut out, "RUSTAM_SESSION", id);
    field(&mut out, "RUSTAM_EVENT", event);
    for (name, value) in fields {
        field(&mut out, name, value);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normal_and_multiline_fields() {
        let bytes = datagram(
            "abc",
            "start",
            "first\nsecond",
            &[("RUSTAM_PID", "42".into())],
        );
        let mut prefix = b"MESSAGE\n".to_vec();
        prefix.extend_from_slice(&12u64.to_le_bytes());
        prefix.extend_from_slice(b"first\nsecond\n");
        assert!(bytes.starts_with(&prefix));
        assert!(
            bytes
                .windows(b"RUSTAM_PID=42\n".len())
                .any(|w| w == b"RUSTAM_PID=42\n")
        );
        assert!(
            bytes
                .windows(b"RUSTAM_SESSION=abc\n".len())
                .any(|w| w == b"RUSTAM_SESSION=abc\n")
        );
    }

    #[test]
    fn a_screen_with_escapes_and_non_ascii_passes_byte_for_byte() {
        let screen = "\x1b[0m\x1b[31mred\r\nидея 漢\x1b[0m";
        let bytes = datagram("abc", "end", "m", &[("RUSTAM_SCREEN", screen.to_owned())]);
        let mut expected = b"RUSTAM_SCREEN\n".to_vec();
        expected.extend_from_slice(&(screen.len() as u64).to_le_bytes());
        expected.extend_from_slice(screen.as_bytes());
        expected.push(b'\n');
        assert!(bytes.windows(expected.len()).any(|w| w == expected.as_slice()));
    }

    #[test]
    fn records_go_to_the_receiver_given_at_creation() {
        let records = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let journal = Journal::new("abc".into(), To::Memory(records.clone()));
        journal.record("start", "Session started", &[]);
        assert_eq!(*records.borrow(), [datagram("abc", "start", "Session started", &[])]);
        // a socket nobody listens on: dropped without an error or a wait
        Journal::new("abc".into(), To::Socket("/nonexistent/journal".into())).record("start", "x", &[]);
    }
}
