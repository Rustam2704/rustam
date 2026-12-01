use calloop::{generic::Generic, Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use rustam_proto::{frame::{encode_frame, FrameParser, Message}, names, Hello, Resize, Role, PROTO};
use std::{cell::RefCell, collections::{BTreeMap, VecDeque}, env, io::{self, Read, Write}, os::unix::net::UnixStream, path::Path, rc::Rc};

pub const MAX_QUEUED: usize = 4 * 1024 * 1024;
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum ConnEvent { Message(Message), PeerNewer(u32), Closed(String) }
#[derive(Debug, Clone)]
pub struct ViewHello { pub size: Resize, pub colors: BTreeMap<String, String>, pub focused: bool }
type EventCallback<'l> = Rc<RefCell<Box<dyn FnMut(ConnEvent) + 'l>>>;
/// `gone`: the peer takes no more bytes (a write found it closed). That is not this side's verdict on the connection:
/// what the peer sent before it went is still to be read, and the reader tells the end once, after it
/// (`ConnEvent::Closed`). The queue is dropped and later messages go nowhere.
struct Outgoing { frames: VecDeque<Vec<u8>>, offset: usize, bytes: usize, gone: bool }
/// A write error that says the peer closed its end, not that this side failed.
fn peer_gone(e: &io::Error) -> bool { matches!(e.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset) }
impl Outgoing {
    fn new() -> Self { Self { frames: VecDeque::new(), offset: 0, bytes: 0, gone: false } }
    fn give_up(&mut self) { self.frames.clear(); self.offset = 0; self.bytes = 0; self.gone = true; }
    fn push(&mut self, frame: Vec<u8>) -> Result<(), String> {
        if self.bytes + frame.len() > MAX_QUEUED { return Err("session output queue is full".into()); }
        self.bytes += frame.len(); self.frames.push_back(frame); Ok(())
    }
    fn flush(&mut self, stream: &UnixStream) -> io::Result<()> {
        let mut stream = stream;
        while let Some(frame) = self.frames.front() {
            match stream.write(&frame[self.offset..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => { self.offset += n; self.bytes -= n; if self.offset == frame.len() { self.frames.pop_front(); self.offset = 0; } },
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}
pub struct Conn<'l, D> {
    handle: LoopHandle<'l, D>, read_token: RegistrationToken, write_token: Rc<RefCell<Option<RegistrationToken>>>,
    stream: Rc<RefCell<UnixStream>>, outgoing: Rc<RefCell<Outgoing>>,
    on_event: EventCallback<'l>,
}
impl<'l, D: 'l> Conn<'l, D> {
    pub fn observer(handle: &LoopHandle<'l, D>, id: &str, on_event: impl FnMut(ConnEvent) + 'l) -> Result<Self, String> {
        let hello = Hello { proto: PROTO, role: Role::Observer, cols: None, rows: None, cell_w: None, cell_h: None,
            colors: BTreeMap::new(), focused: false, take: false,
            build: Some(rustam_proto::build::Build::own()) };
        Self::connect(handle, id, hello, on_event)
    }
    pub fn view(handle: &LoopHandle<'l, D>, id: &str, view: ViewHello, take: bool, on_event: impl FnMut(ConnEvent) + 'l) -> Result<Self, String> {
        let hello = Hello { proto: PROTO, role: Role::View, cols: Some(view.size.cols), rows: Some(view.size.rows),
            cell_w: Some(view.size.cell_w), cell_h: Some(view.size.cell_h), colors: view.colors, focused: view.focused, take,
            build: Some(rustam_proto::build::Build::own()) };
        Self::connect(handle, id, hello, on_event)
    }
    fn connect(handle: &LoopHandle<'l, D>, id: &str, hello: Hello, on_event: impl FnMut(ConnEvent) + 'l) -> Result<Self, String> {
        let runtime = env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
        let path = names::socket_path(Path::new(&runtime), id).ok_or("invalid session id")?;
        let stream = rustam_proto::sock::connect_socket(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut conn = Self::from_stream(handle, stream, on_event)?;
        conn.send(Message::Hello(hello))?;
        Ok(conn)
    }
    pub fn from_stream(handle: &LoopHandle<'l, D>, stream: UnixStream, on_event: impl FnMut(ConnEvent) + 'l) -> Result<Self, String> {
        stream.set_nonblocking(true).map_err(|e| e.to_string())?;
        let read_fd = stream.try_clone().map_err(|e| e.to_string())?;
        let stream = Rc::new(RefCell::new(stream));
        let outgoing = Rc::new(RefCell::new(Outgoing::new()));
        let callback: EventCallback<'l> = Rc::new(RefCell::new(Box::new(on_event)));
        let callback_read = callback.clone();
        let mut parser = FrameParser::default();
        let read_token = handle.insert_source(Generic::new(read_fd, Interest::READ, Mode::Level), move |_, fd, _| {
            let mut buf = [0u8; 8192];
            loop {
                let mut socket = &**fd;
                match socket.read(&mut buf) {
                    Ok(0) => { (callback_read.borrow_mut())(ConnEvent::Closed("session socket closed".into())); return Ok(PostAction::Remove); },
                    Ok(n) => match parser.push(&buf[..n]) {
                        Ok(messages) => for message in messages {
                            if let Message::Welcome(w) = &message && w.proto > PROTO {
                                let _ = fd.shutdown(std::net::Shutdown::Both);
                                (callback_read.borrow_mut())(ConnEvent::PeerNewer(w.proto));
                                return Ok(PostAction::Remove);
                            }
                            (callback_read.borrow_mut())(ConnEvent::Message(message));
                        },
                        Err(e) => { (callback_read.borrow_mut())(ConnEvent::Closed(format!("frame parse: {e:?}"))); return Ok(PostAction::Remove); }
                    },
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => { (callback_read.borrow_mut())(ConnEvent::Closed(e.to_string())); return Ok(PostAction::Remove); }
                }
            }
            Ok(PostAction::Continue)
        }).map_err(|e| e.to_string())?;
        Ok(Self { handle: handle.clone(), read_token, write_token: Rc::new(RefCell::new(None)), stream, outgoing, on_event: callback })
    }
    /// The error: this side gave the connection up (the queue is full, a write failed for a reason of its own); the reader
    /// is stopped and the caller tells it. A peer that closed its end is no error here: its end comes from the reader.
    pub fn send(&mut self, message: Message) -> Result<(), String> {
        if self.outgoing.borrow().gone { return Ok(()); }
        let frame = encode_frame(&message).map_err(|e| format!("frame write: {e:?}"))?;
        let queued = self.outgoing.borrow_mut().push(frame);
        // A failed send is reported by its result only: the handler may be the caller.
        if let Err(e) = queued {
            self.handle.remove(self.read_token);
            if let Some(token) = self.write_token.borrow_mut().take() { self.handle.remove(token); }
            return Err(e);
        }
        let flushed = self.outgoing.borrow_mut().flush(&self.stream.borrow());
        if let Err(e) = &flushed && peer_gone(e) {
            self.outgoing.borrow_mut().give_up();
            if let Some(token) = self.write_token.borrow_mut().take() { self.handle.remove(token); }
            return Ok(());
        }
        if let Err(e) = flushed {
            let reason = e.to_string();
            self.handle.remove(self.read_token);
            if let Some(token) = self.write_token.borrow_mut().take() { self.handle.remove(token); }
            return Err(reason);
        }
        if self.outgoing.borrow().bytes > 0 && self.write_token.borrow().is_none() {
            let write_fd = self.stream.borrow().try_clone().map_err(|e| e.to_string())?;
            let outgoing = self.outgoing.clone();
            let write_token = self.write_token.clone();
            let callback = self.on_event.clone();
            let token = self.handle.insert_source(Generic::new(write_fd, Interest::WRITE, Mode::Level), move |_, fd, _| {
                let flushed = { let mut outgoing = outgoing.borrow_mut(); outgoing.flush(fd).map(|()| outgoing.bytes == 0) };
                match flushed {
                    Ok(true) => { write_token.borrow_mut().take(); Ok(PostAction::Remove) },
                    Ok(false) => Ok(PostAction::Continue),
                    Err(e) if peer_gone(&e) => { outgoing.borrow_mut().give_up(); write_token.borrow_mut().take(); Ok(PostAction::Remove) }
                    Err(e) => { (callback.borrow_mut())(ConnEvent::Closed(e.to_string())); write_token.borrow_mut().take(); Ok(PostAction::Remove) }
                }
            }).map_err(|e| e.to_string())?;
            *self.write_token.borrow_mut() = Some(token);
        }
        Ok(())
    }
}
impl<D> Drop for Conn<'_, D> {
    fn drop(&mut self) { self.handle.remove(self.read_token); if let Some(token) = self.write_token.borrow_mut().take() { self.handle.remove(token); } }
}

#[cfg(test)]
mod tests {
    use super::*;
    use calloop::EventLoop;
    use rustam_proto::{Agents, Welcome};
    use std::time::Duration;

    #[test]
    fn split_frame_newer_peer_and_close() {
        let (client, mut peer) = UnixStream::pair().unwrap();
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let events = Rc::new(RefCell::new(Vec::new()));
        let received = events.clone();
        let _conn = Conn::from_stream(&loop_.handle(), client, move |e| received.borrow_mut().push(e)).unwrap();
        let frame = encode_frame(&Message::Bell).unwrap();
        peer.write_all(&frame[..2]).unwrap();
        loop_.dispatch(Some(Duration::from_millis(20)), &mut ()).unwrap();
        assert!(events.borrow().is_empty());
        peer.write_all(&frame[2..]).unwrap();
        loop_.dispatch(Some(Duration::from_millis(20)), &mut ()).unwrap();
        assert!(matches!(events.borrow().first(), Some(ConnEvent::Message(Message::Bell))));
        let welcome = Welcome { proto: PROTO + 1, id: None, program_pid: None, program_name: None, cwd: None,
            title: None, state: None, claude_session_id: None, agents: Agents::default(), stream_status: None, activity: None, cols: None, rows: None, build: None, claude: None };
        peer.write_all(&encode_frame(&Message::Welcome(welcome)).unwrap()).unwrap();
        loop_.dispatch(Some(Duration::from_millis(20)), &mut ()).unwrap();
        assert!(events.borrow().iter().any(|e| matches!(e, ConnEvent::PeerNewer(n) if *n == PROTO + 1)));
    }
    #[test]
    fn eof_and_queue_limit() {
        let (client, peer) = UnixStream::pair().unwrap();
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let events = Rc::new(RefCell::new(Vec::new()));
        let received = events.clone();
        let mut conn = Conn::from_stream(&loop_.handle(), client, move |e| received.borrow_mut().push(e)).unwrap();
        assert!(conn.send(Message::Input(vec![0; MAX_QUEUED])).is_err());
        assert!(events.borrow().is_empty());
        drop(conn);
        drop(peer);
        let (client, peer) = UnixStream::pair().unwrap();
        let received = events.clone();
        let _conn = Conn::from_stream(&loop_.handle(), client, move |e| received.borrow_mut().push(e)).unwrap();
        // Not a drop: a process forked by a test beside this one holds a copy of the descriptor until its exec.
        peer.shutdown(std::net::Shutdown::Both).unwrap();
        loop_.dispatch(Some(Duration::from_millis(20)), &mut ()).unwrap();
        assert!(events.borrow().iter().filter(|e| matches!(e, ConnEvent::Closed(_))).count() == 1);
    }
    /// A session ends: it says so and closes its socket. A write of this side that comes before those words are read
    /// (a resize, a focus) finds the socket closed: it is no news of its own, and what the session said is read and
    /// comes first, then the end, once.
    #[test]
    fn a_write_to_a_peer_that_closed_leaves_the_end_to_the_reader() {
        let (client, mut peer) = UnixStream::pair().unwrap();
        let mut loop_ = EventLoop::<()>::try_new().unwrap();
        let events = Rc::new(RefCell::new(Vec::new()));
        let received = events.clone();
        let mut conn = Conn::from_stream(&loop_.handle(), client, move |e| received.borrow_mut().push(e)).unwrap();
        peer.write_all(&encode_frame(&Message::Closing).unwrap()).unwrap();
        peer.shutdown(std::net::Shutdown::Both).unwrap();
        assert_eq!(conn.send(Message::Focus(rustam_proto::Focus { focused: false })), Ok(()), "the closed peer is not this side's failure");
        assert_eq!(conn.send(Message::Bell), Ok(()), "later messages go nowhere");
        assert!(events.borrow().is_empty(), "nothing told from inside the call");
        loop_.dispatch(Some(Duration::from_millis(20)), &mut ()).unwrap();
        let events = events.borrow();
        assert!(matches!(&events[..], [ConnEvent::Message(Message::Closing), ConnEvent::Closed(_)]), "{events:?}");
    }
}
