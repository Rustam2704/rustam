use calloop::RegistrationToken;
use rustam_proto::{
    Role,
    frame::{FrameParser, Message, encode_frame},
};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use crate::rundir::RuntimeDir;
use std::path::PathBuf;

/// How far a view may fall behind the live stream before it is told `TooSlow` and closed.
const MAX_PENDING: usize = 4 * 1024 * 1024;

/// One encoded frame waiting for the socket; `live` frames are bounded by `MAX_PENDING`.
struct Pending {
    bytes: Vec<u8>,
    live: bool,
}

pub struct Connection {
    pub stream: UnixStream,
    pub parser: FrameParser,
    pub role: Option<Role>,
    pub token: Option<RegistrationToken>,
    queue: VecDeque<Pending>,
    offset: usize,
    /// All bytes still waiting for the socket.
    queued: usize,
    /// The waiting bytes of the live stream: what the slow-view limit counts.
    queued_live: usize,
    /// Decided to close: nothing more is queued, the connection goes once its queue has been written.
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
            queued_live: 0,
            closing: false,
        })
    }
    fn push(&mut self, bytes: Vec<u8>, live: bool) {
        self.queued += bytes.len();
        if live {
            self.queued_live += bytes.len();
        }
        self.queue.push_back(Pending { bytes, live });
    }
    /// Queues a frame and writes what the socket takes; `false` — the connection is to be dropped now.
    /// The snapshot a view gets at connect (`Welcome`, `Snapshot`, `SnapshotEnd`) is not counted against the
    /// slow-view limit: it is handed over once, whatever its size; the limit guards the live stream after it.
    pub fn enqueue(&mut self, message: Message) -> io::Result<bool> {
        if self.closing {
            // After `TooSlow`, `Closing` or an eviction nothing more goes in: what is queued is written, then the end.
            self.flush()?;
            return Ok(self.queued != 0);
        }
        let live = !matches!(message, Message::Welcome(_) | Message::Snapshot(_) | Message::SnapshotEnd);
        let frame =
            encode_frame(&message).map_err(|e| io::Error::other(format!("frame: {e:?}")))?;
        if live && self.queued_live + frame.len() > MAX_PENDING {
            let too_slow = encode_frame(&Message::TooSlow)
                .map_err(|e| io::Error::other(format!("frame: {e:?}")))?;
            if self.queued_live + too_slow.len() <= MAX_PENDING {
                self.push(too_slow, true);
                self.closing = true;
            } else {
                return Ok(false);
            }
        } else {
            self.push(frame, live);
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
            match (&self.stream).write(&front.bytes[self.offset..]) {
                Ok(0) => break,
                Ok(n) => {
                    self.offset += n;
                    self.queued -= n;
                    if front.live {
                        self.queued_live -= n;
                    }
                    if self.offset == front.bytes.len() {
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
    /// Everything the peer has sent so far, and whether it is still there (`false`: it closed its end). What a peer
    /// sent before it closed is still its request: a client that asks and leaves at once is served.
    pub fn read_messages(&mut self) -> io::Result<(Vec<Message>, bool)> {
        let mut messages = Vec::new();
        let mut buf = [0u8; 16384];
        loop {
            match (&self.stream).read(&mut buf) {
                Ok(0) => return Ok((messages, false)),
                Ok(n) => messages.extend(self.parser.push(&buf[..n]).map_err(|e| {
                    io::Error::new(io::ErrorKind::InvalidData, format!("frame: {e:?}"))
                })?),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok((messages, true)),
                Err(e) => return Err(e),
            }
        }
    }
}

/// The listening socket and its file: `bind` makes the file, and dropping the connections removes it, on every way
/// out of the session (end, error, signal). The runtime directory the file lives in is held here too, so it drops
/// after the file has gone (`RuntimeDir` removes it if the session made it, under `--no-cgroup`).
pub struct Connections {
    pub listener: UnixListener,
    pub peers: BTreeMap<u64, Connection>,
    /// Given up and opened again by `accept` when the process is out of descriptors.
    spare: Option<OwnedFd>,
    next_id: u64,
    path: PathBuf,
    /// Last: fields drop after `Drop::drop` has removed the socket file.
    _dir: RuntimeDir,
}
impl Drop for Connections {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_file(&self.path) && e.kind() != io::ErrorKind::NotFound {
            eprintln!("rustam-session: {}: {e}", self.path.display());
        }
    }
}
impl Connections {
    pub fn bind(runtime: RuntimeDir) -> io::Result<Self> {
        let path = runtime.path().join("sock");
        let listener = rustam_proto::sock::bind_socket(&path)?;
        let this = Self {
            listener,
            peers: BTreeMap::new(),
            spare: open_spare(),
            next_id: 1,
            path,
            _dir: runtime,
        };
        std::fs::set_permissions(&this.path, std::fs::Permissions::from_mode(0o600))?;
        this.listener.set_nonblocking(true)?;
        Ok(this)
    }
    /// Takes every client waiting on the listening socket (it is edge-triggered: all of them, or no new event comes).
    /// A client that cannot be taken is dropped and the session goes on: out of descriptors (EMFILE/ENFILE) the spare
    /// one is given up to accept the client and close it at once, so it sees the socket close, and is opened again.
    pub fn accept(&mut self) -> Vec<u64> {
        let mut ids = Vec::new();
        loop {
            match self.listener.accept() {
                Err(e) if matches!(e.raw_os_error(), Some(libc::EMFILE | libc::ENFILE)) => {
                    // The kernel looks for a free descriptor before it looks at the queue, so a process at its limit
                    // gets this error with nobody waiting too: what the try with the spare given up says decides.
                    self.spare = None;
                    let taken = self.listener.accept();
                    let nobody_waits = matches!(&taken, Err(e) if e.kind() == io::ErrorKind::WouldBlock);
                    drop(taken);
                    self.spare = open_spare();
                    // Nobody waits: the round is over. No spare (nothing could be freed): the round ends too, the next
                    // client's arrival starts the next one — never a loop on the same error.
                    if nobody_waits || self.spare.is_none() {
                        return ids;
                    }
                }
                Ok((stream, _)) => {
                    let id = self.next_id;
                    self.next_id += 1;
                    // A connection that cannot be set up is that client's loss, not the session's.
                    match Connection::new(stream) {
                        Ok(conn) => {
                            self.peers.insert(id, conn);
                            ids.push(id);
                        }
                        Err(e) => eprintln!("rustam-session: a connection was dropped: {e}"),
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return ids,
                // The client gave up between its connect and this accept: the next one is taken.
                Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::Interrupted) => (),
                Err(e) => {
                    eprintln!("rustam-session: accept: {e}");
                    return ids;
                }
            }
        }
    }
}

/// An open `/dev/null` that is held only to be given up when accept runs out of descriptors.
fn open_spare() -> Option<OwnedFd> {
    std::fs::OpenOptions::new().read(true).open("/dev/null").ok().map(OwnedFd::from)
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
        conn.queued_live = MAX_PENDING - 2;
        assert!(!conn.enqueue(Message::Output(vec![1; 100])).unwrap());
    }
    /// A snapshot bigger than the limit goes in whole to a view that has not read yet; the live stream after it is
    /// still bounded by the limit.
    #[test]
    fn the_snapshot_is_not_counted_against_the_slow_view_limit() {
        let (writer, _reader) = UnixStream::pair().unwrap();
        let mut conn = Connection::new(writer).unwrap();
        for _ in 0..24 {
            assert!(conn.enqueue(Message::Snapshot(vec![b'x'; 256 * 1024])).unwrap());
        }
        assert!(conn.enqueue(Message::SnapshotEnd).unwrap());
        assert!(!conn.closing, "the snapshot ({} bytes waiting) tripped the limit", conn.queued);
        assert!(conn.queued > MAX_PENDING);
        while !conn.closing {
            assert!(conn.enqueue(Message::Output(vec![b'y'; 64 * 1024])).unwrap());
            assert!(conn.queued_live <= MAX_PENDING);
        }
        assert!(matches!(conn.queue.back(), Some(Pending { live: true, .. })));
    }
    /// After `TooSlow` nothing more lands behind it: a later piece would be a hole in what the view sees.
    #[test]
    fn nothing_is_queued_after_too_slow() {
        let (writer, _reader) = UnixStream::pair().unwrap();
        let mut conn = Connection::new(writer).unwrap();
        while !conn.closing {
            conn.enqueue(Message::Output(vec![b'y'; 64 * 1024])).unwrap();
        }
        let too_slow = encode_frame(&Message::TooSlow).unwrap();
        assert_eq!(conn.queue.back().map(|p| &p.bytes), Some(&too_slow));
        let (frames, bytes) = (conn.queue.len(), conn.queued);
        assert!(MAX_PENDING - conn.queued_live > 100, "a small frame would fit under the limit");
        assert!(conn.enqueue(Message::Output(vec![b'z'; 10])).unwrap());
        assert_eq!((conn.queue.len(), conn.queued), (frames, bytes), "a frame went in after TooSlow");
    }
}
