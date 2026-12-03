//! Wayland clipboard and primary selection: the compositor knows what lies in them; the window keeps only the
//! text or the picture it offered itself (until the compositor cancels the source) and takes the current offers from the devices
//! as events deliver them. Pipes are calloop sources: nothing here blocks the loop, nothing polls.

use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::rc::Rc;

use calloop::{LoopHandle, PostAction};
use smithay_client_toolkit::data_device_manager::data_device::DataDevice;
use smithay_client_toolkit::data_device_manager::data_offer::DragOffer;
use smithay_client_toolkit::data_device_manager::data_source::CopyPasteSource;
use smithay_client_toolkit::data_device_manager::{DataDeviceManagerState, ReadPipe, WritePipe};
use smithay_client_toolkit::primary_selection::device::PrimarySelectionDevice;
use smithay_client_toolkit::primary_selection::selection::PrimarySelectionSource;
use smithay_client_toolkit::primary_selection::PrimarySelectionManagerState;
use wayland_client::globals::GlobalList;
use wayland_client::protocol::wl_data_source::WlDataSource;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::QueueHandle;
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1;

use super::window::Win;
use crate::app::{Board, CopyAsk, ImageCopy, PasteAsk, Pasted};

/// Reading more than this from a pipe is cut off: the paste becomes `Pasted::Empty`.
pub const READ_LIMIT: usize = 64 * 1024 * 1024;

/// Types the window offers for its own text.
const OFFERED: [&str; 5] = [
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "STRING",
    "TEXT",
];
/// Text types the window reads, best first.
const READ_TEXT: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
pub const URI_LIST: &str = "text/uri-list";
const IMAGES: [&str; 6] = [
    "image/png",
    "image/jpeg",
    "image/jpg",
    "image/gif",
    "image/webp",
    "image/bmp",
];

/// What to read from an offer, decided from its advertised types alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    /// `text/uri-list`.
    Files,
    /// A picture and no text: read only when the receiver asked for pictures (`Clipboard::paste_picture`).
    Image,
    /// Read this text type (spelled as the offer spelled it).
    Text(String),
    Empty,
}

fn has(mimes: &[String], want: &str) -> Option<String> {
    mimes.iter().find(|m| m.eq_ignore_ascii_case(want)).cloned()
}

pub fn pick(mimes: &[String]) -> Pick {
    if has(mimes, URI_LIST).is_some() {
        return Pick::Files;
    }
    if let Some(m) = READ_TEXT.iter().find_map(|t| has(mimes, t)) {
        return Pick::Text(m);
    }
    if IMAGES.iter().any(|i| has(mimes, i).is_some()) {
        return Pick::Image;
    }
    Pick::Empty
}

/// `text/uri-list` body: one URI per line, `#` lines are comments. Only `file://` URIs (no host or `localhost`)
/// become paths; `%XX` is decoded as bytes.
pub fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let rest = l.strip_prefix("file://")?;
            let path = if rest.starts_with('/') {
                rest
            } else {
                let (host, tail) = rest.split_at(rest.find('/')?);
                if !host.eq_ignore_ascii_case("localhost") {
                    return None;
                }
                tail
            };
            Some(PathBuf::from(std::ffi::OsString::from_vec(percent_decode(path))))
        })
        .collect()
}

pub(crate) fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (
                (b[i + 1] as char).to_digit(16),
                (b[i + 2] as char).to_digit(16),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

/// Where what a pipe delivers goes: the answer to a paste (with its asker's ticket), or the files of a drop at a point
/// of the window.
#[derive(Clone, Copy, Debug)]
pub enum Target {
    Board(PasteAsk),
    Drop { x: f64, y: f64 },
}

/// A dragged offer that carries a list of files (the only kind the window takes).
pub fn offers_files(offer: &DragOffer) -> bool {
    offer.with_mime_types(|mimes| pick(mimes) == Pick::Files)
}

/// The picture type to read from an offer that holds a picture and no text: the first of `IMAGES` (the old hub's
/// `IMAGE_MIMES`, in its order) that the offer has, spelled as the offer spelled it.
pub fn picture_type(mimes: &[String]) -> Option<String> {
    IMAGES.iter().find_map(|i| has(mimes, i))
}

/// What the bytes read from the pipe mean.
#[derive(Clone)]
enum Kind {
    Text,
    Files,
    /// A picture of this type.
    Picture(String),
}

fn finish(kind: &Kind, bytes: &[u8]) -> Pasted {
    match kind {
        // A picture announced and none read is a picture all the same: its receiver says it could not be read.
        Kind::Picture(mime) => Pasted::Picture { mime: mime.clone(), bytes: bytes.to_vec() },
        Kind::Text => Pasted::Text(String::from_utf8_lossy(bytes).into_owned()),
        Kind::Files => {
            let files = parse_uri_list(&String::from_utf8_lossy(bytes));
            if files.is_empty() { Pasted::Empty } else { Pasted::Files(files) }
        }
    }
}

/// What this window put on a board: its text (offered as `OFFERED`), or a picture in each of the types it offers.
enum Held {
    Text(Rc<str>),
    Image(Vec<(&'static str, Rc<[u8]>)>),
}
impl Held {
    /// The bytes to write for a send request of type `mime`: `None` for a type this window did not offer.
    fn bytes_for(&self, mime: &str) -> Option<Rc<[u8]>> {
        match self {
            Held::Text(text) => OFFERED.iter().any(|m| m.eq_ignore_ascii_case(mime)).then(|| Rc::<[u8]>::from(text.clone())),
            Held::Image(types) => types.iter().find(|(m, _)| m.eq_ignore_ascii_case(mime)).map(|(_, bytes)| bytes.clone()),
        }
    }
}

/// The types a copied picture is offered in, each with its bytes, best first: the file's own type, `image/png` (the
/// picture made PNG when the file is not one: most programs paste only that), and `text/uri-list` with the file's URI.
pub fn image_types(image: ImageCopy) -> Vec<(&'static str, Rc<[u8]>)> {
    let ImageCopy { mime, bytes, png, path } = image;
    let mut types = vec![(mime, Rc::<[u8]>::from(bytes))];
    if let Some(png) = png {
        types.push(("image/png", Rc::from(png)));
    }
    types.push((URI_LIST, Rc::from(format!("{}\r\n", file_uri(&path)).into_bytes())));
    types
}

/// `file://` and the path, every byte but the unreserved ones and `/` written as `%XX` (RFC 8089; `parse_uri_list` reads it
/// back).
pub fn file_uri(path: &std::path::Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_' | b'~') {
            uri.push(char::from(b));
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

struct Own<S> {
    source: S,
    held: Held,
}

/// The order of the copies asked of the window (`CopyAsk`, in the order they were asked, pass after pass): the one owner of
/// "which ask is the latest". A picture is made ready off the loop and comes later than its ask; it is taken only when its
/// ask is still the latest one on the clipboard.
#[derive(Default)]
pub struct Order {
    /// The picture ask that is the latest ask on the clipboard, while its picture is not there yet.
    awaited: Option<u64>,
}
impl Order {
    /// Whether the ask is to be done now: a text always (one on the clipboard ends the wait for a picture), a picture only
    /// as the answer to the latest ask; an ask of a picture only starts its wait.
    pub fn take(&mut self, ask: &CopyAsk) -> bool {
        match ask {
            CopyAsk::Text(Board::Clipboard, _) => { self.awaited = None; true }
            CopyAsk::Text(Board::Primary, _) => true,
            CopyAsk::ImageAsked(ticket) => { self.awaited = Some(*ticket); false }
            CopyAsk::Image(ticket, _) => self.awaited.take_if(|awaited| awaited == ticket).is_some(),
        }
    }
    /// The compositor showed a new clipboard selection. While the window owns a clipboard source, it is the echo of the
    /// window's own copy: another program's copy cancels that source first (`taken_away`). Owning none, it is another
    /// program's copy, the latest one on the clipboard: the picture waited for is not put over it.
    pub fn offered(&mut self, owning: bool) {
        if !owning { self.awaited = None; }
    }
    /// The window's clipboard source was cancelled: another program copied after the window's last ask.
    pub fn taken_away(&mut self) {
        self.awaited = None;
    }
}

/// Devices, managers and the sources this window owns. One instance in `Win`.
pub struct Clipboard {
    data_manager: Option<DataDeviceManagerState>,
    primary_manager: Option<PrimarySelectionManagerState>,
    data_device: Option<DataDevice>,
    primary_device: Option<PrimarySelectionDevice>,
    own_clipboard: Option<Own<CopyPasteSource>>,
    own_primary: Option<Own<PrimarySelectionSource>>,
    /// The order of the copies asked: a picture that comes late is not put over a later ask.
    order: Order,
    /// Serial of the latest key or button event: the compositor accepts a new selection only with it.
    serial: u32,
}

impl Clipboard {
    pub fn bind(globals: &GlobalList, qh: &QueueHandle<Win>) -> Self {
        Self {
            data_manager: DataDeviceManagerState::bind(globals, qh).ok(),
            primary_manager: PrimarySelectionManagerState::bind(globals, qh).ok(),
            data_device: None,
            primary_device: None,
            own_clipboard: None,
            own_primary: None,
            order: Order::default(),
            serial: 0,
        }
    }
    /// One copy asked of the window, in the order asked (`Order`): a text becomes the board's, a picture the clipboard's
    /// when its ask is still the latest. True when a picture was put on the clipboard.
    pub fn ask(&mut self, ask: CopyAsk, qh: &QueueHandle<Win>) -> bool {
        if !self.order.take(&ask) { return false; }
        match ask {
            CopyAsk::Text(board, text) => { self.copy(board, text, qh); false }
            CopyAsk::Image(_, image) => self.copy_image(image, qh),
            CopyAsk::ImageAsked(_) => false,
        }
    }
    /// The first seat gets the devices; they live as long as the window.
    pub fn seat_added(&mut self, qh: &QueueHandle<Win>, seat: &WlSeat) {
        if self.data_device.is_none() {
            self.data_device = self.data_manager.as_ref().map(|m| m.get_data_device(qh, seat));
        }
        if self.primary_device.is_none() {
            self.primary_device = self
                .primary_manager
                .as_ref()
                .map(|m| m.get_selection_device(qh, seat));
        }
    }
    /// The offer of the drag in progress over the window, if any.
    pub fn drag_offer(&self) -> Option<DragOffer> {
        self.data_device.as_ref()?.data().drag_offer()
    }
    /// The drop was accepted: read the list of files from the offer. The answer comes through `Win::deliver_to`
    /// when the pipe is read; the offer is finished and destroyed then. An error leaves the offer to the caller.
    pub fn take_drop(&self, offer: &DragOffer, handle: &LoopHandle<'static, Win>) -> Result<(), Box<dyn std::error::Error>> {
        let pipe = offer.receive(URI_LIST.to_string())?;
        start_read(handle, pipe, Target::Drop { x: offer.x, y: offer.y }, Kind::Files, Some(offer.clone()))
    }
    pub fn note_serial(&mut self, serial: u32) {
        self.serial = serial;
    }
    /// The serial of the last input the window had (a key, a press, a touch); `None` before any.
    pub fn last_serial(&self) -> Option<u32> {
        Some(self.serial).filter(|serial| *serial != 0)
    }
    /// Become the owner of the selection with this text.
    pub fn copy(&mut self, board: Board, text: String, qh: &QueueHandle<Win>) {
        let text: Rc<str> = text.into();
        match board {
            Board::Clipboard => {
                let (Some(m), Some(d)) = (&self.data_manager, &self.data_device) else {
                    eprintln!("rustam: no data device manager, clipboard copy dropped");
                    return;
                };
                let source = m.create_copy_paste_source(qh, OFFERED);
                source.set_selection(d, self.serial);
                self.own_clipboard = Some(Own { source, held: Held::Text(text) });
            }
            Board::Primary => {
                let (Some(m), Some(d)) = (&self.primary_manager, &self.primary_device) else {
                    eprintln!("rustam: no primary selection manager, primary copy dropped");
                    return;
                };
                let source = m.create_selection_source(qh, OFFERED);
                source.set_selection(d, self.serial);
                self.own_primary = Some(Own { source, held: Held::Text(text) });
            }
        }
    }
    /// Become the owner of the clipboard with this picture: the source offers `image_types` and holds their bytes until
    /// the compositor cancels it.
    fn copy_image(&mut self, image: ImageCopy, qh: &QueueHandle<Win>) -> bool {
        let (Some(m), Some(d)) = (&self.data_manager, &self.data_device) else {
            eprintln!("rustam: no data device manager, image copy dropped");
            return false;
        };
        let types = image_types(image);
        let source = m.create_copy_paste_source(qh, types.iter().map(|(mime, _)| *mime));
        source.set_selection(d, self.serial);
        self.own_clipboard = Some(Own { source, held: Held::Image(types) });
        true
    }
    /// The text of the selection if this window is its owner with a text.
    pub fn own_text(&self, board: Board) -> Option<Rc<str>> {
        let own = match board {
            Board::Clipboard => self.own_clipboard.as_ref().map(|o| &o.held),
            Board::Primary => self.own_primary.as_ref().map(|o| &o.held),
        };
        match own? {
            Held::Text(text) => Some(text.clone()),
            Held::Image(_) => None,
        }
    }
    /// A source of the window was cancelled. The window replaces its own source before the old one is cancelled, so the
    /// current one cancelled means another program took the clipboard.
    pub fn clipboard_cancelled(&mut self, source: &WlDataSource) {
        if self.own_clipboard.as_ref().is_some_and(|o| o.source.inner() == source) {
            self.own_clipboard = None;
            self.order.taken_away();
        }
    }
    /// The compositor showed a new clipboard selection (`Order::offered`).
    pub fn clipboard_offered(&mut self) {
        self.order.offered(self.own_clipboard.is_some());
    }
    pub fn primary_cancelled(&mut self, source: &ZwpPrimarySelectionSourceV1) {
        if self.own_primary.as_ref().is_some_and(|o| o.source.inner() == source) {
            self.own_primary = None;
        }
    }
    /// The bytes to write for a send request on our clipboard source, if the source is ours and the type is one we offered.
    pub fn clipboard_send(&self, source: &WlDataSource, mime: &str) -> Option<Rc<[u8]>> {
        self.own_clipboard.as_ref().filter(|o| o.source.inner() == source)?.held.bytes_for(mime)
    }
    pub fn primary_send(&self, source: &ZwpPrimarySelectionSourceV1, mime: &str) -> Option<Rc<[u8]>> {
        self.own_primary.as_ref().filter(|o| o.source.inner() == source)?.held.bytes_for(mime)
    }
    /// Types of the offer the compositor currently shows for this board.
    fn offered_types(&self, board: Board) -> Option<Vec<String>> {
        match board {
            Board::Clipboard => self
                .data_device
                .as_ref()?
                .data()
                .selection_offer()
                .map(|o| o.with_mime_types(<[String]>::to_vec)),
            Board::Primary => self
                .primary_device
                .as_ref()?
                .data()
                .selection_offer()
                .map(|o| o.with_mime_types(<[String]>::to_vec)),
        }
    }
    fn receive(&self, board: Board, mime: String) -> std::io::Result<ReadPipe> {
        let none = || std::io::Error::new(ErrorKind::NotFound, "no selection offer");
        match board {
            Board::Clipboard => self
                .data_device
                .as_ref()
                .and_then(|d| d.data().selection_offer())
                .ok_or_else(none)?
                .receive(mime)
                .map_err(|e| std::io::Error::other(e.to_string())),
            Board::Primary => self
                .primary_device
                .as_ref()
                .and_then(|d| d.data().selection_offer())
                .ok_or_else(none)?
                .receive(mime),
        }
    }
    /// Ask for what lies in the board. `Some(answer)` is ready now; `None`: a pipe was started and the answer
    /// comes through `Win::deliver` when it is read.
    pub fn paste(&self, ask: PasteAsk, handle: &LoopHandle<'static, Win>) -> Option<Pasted> {
        self.read(ask, handle, false)
    }
    /// The same, and a bare picture is read too (the answer is `Pasted::Picture`).
    pub fn paste_picture(&self, ask: PasteAsk, handle: &LoopHandle<'static, Win>) -> Option<Pasted> {
        self.read(ask, handle, true)
    }
    fn read(&self, ask: PasteAsk, handle: &LoopHandle<'static, Win>, pictures: bool) -> Option<Pasted> {
        let board = ask.board;
        if let Some(text) = self.own_text(board) {
            return Some(Pasted::Text(text.to_string()));
        }
        let Some(mimes) = self.offered_types(board) else {
            return Some(Pasted::Empty);
        };
        let (mime, kind) = match pick(&mimes) {
            Pick::Empty => return Some(Pasted::Empty),
            Pick::Image => match picture_type(&mimes).filter(|_| pictures) {
                Some(m) => (m.clone(), Kind::Picture(m)),
                None => return Some(Pasted::Image),
            },
            Pick::Files => (URI_LIST.to_string(), Kind::Files),
            Pick::Text(m) => (m, Kind::Text),
        };
        match self.receive(board, mime) {
            Ok(pipe) => match start_read(handle, pipe, Target::Board(ask), kind, None) {
                Ok(()) => None,
                Err(e) => {
                    eprintln!("rustam: paste: cannot watch the pipe: {e}");
                    Some(Pasted::Empty)
                }
            },
            Err(e) => {
                eprintln!("rustam: paste: cannot receive: {e}");
                Some(Pasted::Empty)
            }
        }
    }
}

fn set_nonblocking(fd: BorrowedFd<'_>) -> std::io::Result<()> {
    let raw = fd.as_raw_fd();
    // SAFETY: fcntl on a descriptor that is borrowed for the whole call; no memory is passed.
    let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: as above.
    if unsafe { libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn start_read(
    handle: &LoopHandle<'static, Win>,
    pipe: ReadPipe,
    target: Target,
    kind: Kind,
    offer: Option<DragOffer>,
) -> Result<(), Box<dyn std::error::Error>> {
    set_nonblocking(pipe.as_fd())?;
    let mut bytes: Vec<u8> = Vec::new();
    // The answer, and for a drop the end of the transfer: the source learns it is done, the offer goes.
    let end = move |win: &mut Win, content: Pasted| {
        win.deliver_to(target, content);
        if let Some(offer) = &offer {
            offer.finish();
            offer.destroy();
        }
    };
    handle
        .insert_source(pipe, move |(), file, win| {
            let mut file: &File = file;
            let mut chunk = [0u8; 16 * 1024];
            loop {
                match file.read(&mut chunk) {
                    Ok(0) => {
                        end(win, finish(&kind, &bytes));
                        return PostAction::Remove;
                    }
                    Ok(n) => {
                        if bytes.len() + n > READ_LIMIT {
                            eprintln!("rustam: paste: more than {} MiB, dropped", READ_LIMIT >> 20);
                            end(win, Pasted::Empty);
                            return PostAction::Remove;
                        }
                        bytes.extend_from_slice(&chunk[..n]);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => return PostAction::Continue,
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) => {
                        eprintln!("rustam: paste: read failed: {e}");
                        end(win, Pasted::Empty);
                        return PostAction::Remove;
                    }
                }
            }
        })
        .map_err(|e| e.error)?;
    Ok(())
}

/// Write the bytes (a text, a picture) into the pipe of whoever asked, as the pipe takes it: a write that would block
/// waits for the pipe to be writable again, so a big picture never blocks the loop.
pub fn start_write(handle: &LoopHandle<'static, Win>, pipe: WritePipe, bytes: Rc<[u8]>) {
    if let Err(e) = set_nonblocking(pipe.as_fd()) {
        eprintln!("rustam: copy: cannot make the pipe non-blocking: {e}");
        return;
    }
    let mut done = 0usize;
    let inserted = handle.insert_source(pipe, move |(), file, _| {
        let mut file: &File = file;
        while done < bytes.len() {
            match file.write(&bytes[done..]) {
                Ok(0) => return PostAction::Remove,
                Ok(n) => done += n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return PostAction::Continue,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => {
                    // The reader may simply have gone away (a broken pipe is not worth a line).
                    if e.kind() != ErrorKind::BrokenPipe {
                        eprintln!("rustam: copy: write failed: {e}");
                    }
                    return PostAction::Remove;
                }
            }
        }
        PostAction::Remove
    });
    if let Err(e) = inserted {
        eprintln!("rustam: copy: cannot watch the pipe: {}", e.error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn file_list_wins_over_everything() {
        let m = v(&["text/plain;charset=utf-8", "image/png", "text/uri-list", "UTF8_STRING"]);
        assert_eq!(pick(&m), Pick::Files);
    }
    #[test]
    fn picture_without_text_is_not_read() {
        assert_eq!(pick(&v(&["image/png", "application/x-foo"])), Pick::Image);
        assert_eq!(pick(&v(&["image/webp"])), Pick::Image);
        assert_eq!(pick(&v(&["image/jpg"])), Pick::Image);
    }
    #[test]
    fn picture_with_text_is_text() {
        assert_eq!(
            pick(&v(&["image/png", "text/plain"])),
            Pick::Text("text/plain".into())
        );
    }
    #[test]
    fn text_types_in_order_of_preference() {
        assert_eq!(
            pick(&v(&["text/plain", "UTF8_STRING", "text/plain;charset=utf-8"])),
            Pick::Text("text/plain;charset=utf-8".into())
        );
        assert_eq!(
            pick(&v(&["text/plain", "UTF8_STRING"])),
            Pick::Text("UTF8_STRING".into())
        );
        assert_eq!(pick(&v(&["text/plain"])), Pick::Text("text/plain".into()));
        assert_eq!(
            pick(&v(&["text/plain;charset=UTF-8"])),
            Pick::Text("text/plain;charset=UTF-8".into()),
            "the type is returned as the offer spelled it"
        );
    }
    #[test]
    fn nothing_useful_is_empty() {
        assert_eq!(pick(&[]), Pick::Empty);
        assert_eq!(pick(&v(&["application/x-foo", "STRING"])), Pick::Empty);
    }

    #[test]
    fn uri_list_decodes_percent_escapes() {
        let got = parse_uri_list("file:///home/a/My%20File.txt\n");
        assert_eq!(got, vec![PathBuf::from("/home/a/My File.txt")]);
    }
    #[test]
    fn uri_list_decodes_cyrillic() {
        let got = parse_uri_list("file:///home/a/%D0%BF%D1%80%D0%B8%D0%B2%D0%B5%D1%82.txt");
        assert_eq!(got, vec![PathBuf::from("/home/a/привет.txt")]);
    }
    #[test]
    fn uri_list_skips_comments_blank_and_foreign_lines() {
        let text = "# a comment\r\nfile:///a/b\r\n\r\nhttps://example.com/x\r\nfile://otherhost/c\r\nfile://localhost/d\r\nfile:///e%2\r\n";
        assert_eq!(
            parse_uri_list(text),
            vec![PathBuf::from("/a/b"), PathBuf::from("/d"), PathBuf::from("/e%2")]
        );
    }
    #[test]
    fn uri_list_without_files_gives_nothing() {
        assert!(parse_uri_list("# only a comment\r\n").is_empty());
        assert_eq!(finish(&Kind::Files, b"https://x.y/z\n"), Pasted::Empty);
        assert_eq!(
            finish(&Kind::Text, "привет".as_bytes()),
            Pasted::Text("привет".into())
        );
    }
    #[test]
    fn the_picture_type_is_the_first_of_the_old_hubs_list_and_its_bytes_are_the_paste() {
        assert_eq!(picture_type(&v(&["image/webp", "image/JPEG", "image/png"])), Some("image/png".into()));
        assert_eq!(picture_type(&v(&["image/webp", "image/JPEG"])), Some("image/JPEG".into()));
        assert_eq!(picture_type(&v(&["text/plain"])), None);
        assert_eq!(
            finish(&Kind::Picture("image/png".into()), b"\x89PNG"),
            Pasted::Picture { mime: "image/png".into(), bytes: b"\x89PNG".to_vec() }
        );
        assert_eq!(finish(&Kind::Picture("image/png".into()), b""), Pasted::Picture { mime: "image/png".into(), bytes: Vec::new() }, "its receiver tells it could not be read");
    }

    /// The asks `asks` in order through `Order`: which of them are done.
    fn done(asks: &[CopyAsk]) -> Vec<CopyAsk> {
        let mut order = Order::default();
        asks.iter().filter(|a| order.take(a)).cloned().collect()
    }
    fn picture(name: &str) -> ImageCopy { ImageCopy { mime: "image/png", bytes: b"\x89PNG".to_vec(), png: None, path: name.into() } }
    #[test]
    fn a_text_copied_while_a_picture_is_made_ready_stays_on_the_clipboard() {
        let text = CopyAsk::Text(Board::Clipboard, "typed".into());
        let asks = [CopyAsk::ImageAsked(7), text.clone(), CopyAsk::Image(7, picture("/p/a.png"))];
        assert_eq!(done(&asks), [text], "the picture that comes after the text is dropped");
        // A primary selection made meanwhile is another board: the picture still goes to the clipboard.
        let primary = CopyAsk::Text(Board::Primary, "selected".into());
        let asks = [CopyAsk::ImageAsked(8), primary.clone(), CopyAsk::Image(8, picture("/p/a.png"))];
        assert_eq!(done(&asks), [primary, CopyAsk::Image(8, picture("/p/a.png"))]);
    }
    #[test]
    fn of_two_pictures_asked_the_second_is_on_the_clipboard_whichever_is_ready_first() {
        let (a, b) = (CopyAsk::Image(1, picture("/p/a.png")), CopyAsk::Image(2, picture("/p/b.png")));
        assert_eq!(done(&[CopyAsk::ImageAsked(1), CopyAsk::ImageAsked(2), a.clone(), b.clone()]), std::slice::from_ref(&b));
        assert_eq!(done(&[CopyAsk::ImageAsked(1), CopyAsk::ImageAsked(2), b.clone(), a.clone()]), std::slice::from_ref(&b), "the first, late, does not replace it");
        assert_eq!(done(&[CopyAsk::ImageAsked(2), b.clone(), b.clone()]), [b], "taken once");
    }
    #[test]
    fn another_programs_copy_made_while_a_picture_is_made_ready_stays_on_the_clipboard() {
        let image = || CopyAsk::Image(9, picture("/p/a.png"));
        // The window owns no clipboard source: a selection shown meanwhile is another program's.
        let mut order = Order::default();
        assert!(!order.take(&CopyAsk::ImageAsked(9)));
        order.offered(false);
        assert!(!order.take(&image()), "the picture does not replace the other program's copy");
        // The window owns a source: another program's copy cancels it.
        let mut order = Order::default();
        assert!(!order.take(&CopyAsk::ImageAsked(9)));
        order.taken_away();
        assert!(!order.take(&image()), "nor after the window's own source was taken away");
        // The echo of the window's own copy, shown while it owns the source, is not another program's.
        let mut order = Order::default();
        assert!(!order.take(&CopyAsk::ImageAsked(9)));
        order.offered(true);
        assert!(order.take(&image()), "the window's own selection does not end the wait");
    }
    #[test]
    fn a_picture_asked_after_a_text_is_on_the_clipboard() {
        let text = CopyAsk::Text(Board::Clipboard, "typed".into());
        let image = CopyAsk::Image(3, picture("/p/a.png"));
        assert_eq!(done(&[text.clone(), CopyAsk::ImageAsked(3), image.clone()]), [text, image]);
    }

    fn offered(types: &[(&'static str, Rc<[u8]>)]) -> Vec<&'static str> {
        types.iter().map(|(m, _)| *m).collect()
    }
    #[test]
    fn a_copied_picture_is_offered_in_its_own_type_as_png_and_as_its_file() {
        let jpeg = ImageCopy { mime: "image/jpeg", bytes: vec![0xff, 0xd8, 1], png: Some(b"\x89PNG-made".to_vec()), path: "/home/someone/My shots/a#1.jpg".into() };
        let types = image_types(jpeg);
        assert_eq!(offered(&types), ["image/jpeg", "image/png", "text/uri-list"]);
        let held = Held::Image(types);
        assert_eq!(held.bytes_for("image/jpeg").as_deref(), Some(&[0xff, 0xd8, 1][..]), "the file's own bytes");
        assert_eq!(held.bytes_for("IMAGE/PNG").as_deref(), Some(&b"\x89PNG-made"[..]), "the picture made PNG");
        let uri = held.bytes_for("text/uri-list").expect("the file's URI");
        assert_eq!(&*uri, b"file:///home/someone/My%20shots/a%231.jpg\r\n");
        assert_eq!(parse_uri_list(&String::from_utf8_lossy(&uri)), [PathBuf::from("/home/someone/My shots/a#1.jpg")], "read back as the same path");
        assert_eq!(held.bytes_for("text/plain"), None, "a type not offered is not written");

        let png = ImageCopy { mime: "image/png", bytes: b"\x89PNG".to_vec(), png: None, path: "/p/b.png".into() };
        let types = image_types(png);
        assert_eq!(offered(&types), ["image/png", "text/uri-list"], "a PNG is offered once, in its own bytes");
        assert_eq!(Held::Image(types).bytes_for("image/png").as_deref(), Some(&b"\x89PNG"[..]));
    }
    #[test]
    fn a_copied_text_is_written_in_every_text_type_it_offers() {
        let held = Held::Text("привет".into());
        for mime in OFFERED {
            assert_eq!(held.bytes_for(mime).as_deref(), Some("привет".as_bytes()));
        }
        assert_eq!(held.bytes_for("image/png"), None);
        assert_eq!(file_uri(std::path::Path::new("/a/привет")), "file:///a/%D0%BF%D1%80%D0%B8%D0%B2%D0%B5%D1%82");
    }
}
