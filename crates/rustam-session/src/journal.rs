use std::os::unix::net::UnixDatagram;

pub struct Journal {
    id: String,
    socket: Option<UnixDatagram>,
}

impl Journal {
    pub fn new(id: String) -> Self {
        let socket = UnixDatagram::unbound().ok().and_then(|socket| {
            socket.set_nonblocking(true).ok()?;
            Some(socket)
        });
        Self { id, socket }
    }

    pub fn record(&self, event: &str, message: &str, fields: &[(&str, String)]) {
        let Some(socket) = &self.socket else { return };
        let datagram = datagram(&self.id, event, message, fields);
        // The journal is best effort. Never wait for its receive buffer.
        let _ = socket.send_to(&datagram, "/run/systemd/journal/socket");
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
}
