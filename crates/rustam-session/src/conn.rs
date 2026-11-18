use calloop::RegistrationToken;
use rustam_proto::{
    Role,
    frame::{FrameParser, Message, encode_frame},
};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

const MAX_PENDING: usize = 4 * 1024 * 1024;

pub struct Connection {
    pub stream: UnixStream,
    pub parser: FrameParser,
    pub role: Option<Role>,
    pub token: Option<RegistrationToken>,
    queue: VecDeque<Vec<u8>>,
    offset: usize,
    queued: usize,
    pub closing: bool,
}
impl Connection {
    pub fn new(stream: UnixStream) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            parser: FrameParser::default(),
            role: None,
            token: None,
            queue: VecDeque::new(),
            offset: 0,
            queued: 0,
            closing: false,
        })
    }
    pub fn enqueue(&mut self, message: Message) -> io::Result<bool> {
        let frame =
            encode_frame(&message).map_err(|e| io::Error::other(format!("frame: {e:?}")))?;
        if self.queued + frame.len() > MAX_PENDING {
            let too_slow = encode_frame(&Message::TooSlow)
                .map_err(|e| io::Error::other(format!("frame: {e:?}")))?;
            if self.queued + too_slow.len() <= MAX_PENDING {
                self.queued += too_slow.len();
                self.queue.push_back(too_slow);
                self.closing = true;
            } else {
                return Ok(false);
            }
        } else {
            self.queued += frame.len();
            self.queue.push_back(frame);
        }
        self.flush()?;
        Ok(!self.closing || self.queued != 0)
    }
    /// The pid of the process on the other end of the socket, as the kernel recorded it at connect.
    pub fn peer_pid(&self) -> Option<u32> {
        let cred = rustix::net::sockopt::socket_peercred(&self.stream).ok()?;
        Some(cred.pid.as_raw_nonzero().get() as u32)
    }
    pub fn queued_empty(&self) -> bool {
        self.queued == 0
    }
    pub fn flush(&mut self) -> io::Result<()> {
        while let Some(front) = self.queue.front() {
            match (&self.stream).write(&front[self.offset..]) {
                Ok(0) => break,
                Ok(n) => {
                    self.offset += n;
                    self.queued -= n;
                    if self.offset == front.len() {
                        self.queue.pop_front();
                        self.offset = 0;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    pub fn read_messages(&mut self) -> io::Result<Option<Vec<Message>>> {
        let mut messages = Vec::new();
        let mut buf = [0u8; 16384];
        loop {
            match (&self.stream).read(&mut buf) {
                Ok(0) => return Ok(None),
                Ok(n) => messages.extend(self.parser.push(&buf[..n]).map_err(|e| {
                    io::Error::new(io::ErrorKind::InvalidData, format!("frame: {e:?}"))
                })?),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(Some(messages)),
                Err(e) => return Err(e),
            }
        }
    }
}

pub struct Connections {
    pub listener: UnixListener,
    pub peers: BTreeMap<u64, Connection>,
    next_id: u64,
}
impl Connections {
    pub fn bind(runtime: &Path) -> io::Result<Self> {
        let path = runtime.join("sock");
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            peers: BTreeMap::new(),
            next_id: 1,
        })
    }
    pub fn accept(&mut self) -> io::Result<Vec<u64>> {
        let mut ids = Vec::new();
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    let id = self.next_id;
                    self.next_id += 1;
                    self.peers.insert(id, Connection::new(stream)?);
                    ids.push(id);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(ids),
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    #[test]
    fn overflow_disconnects() {
        let (writer, _reader) = UnixStream::pair().unwrap();
        let mut conn = Connection::new(writer).unwrap();
        conn.queued = MAX_PENDING - 2;
        assert!(!conn.enqueue(Message::Output(vec![1; 100])).unwrap());
    }
}
