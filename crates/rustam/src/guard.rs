//! `rustam --guard <id> <unit>`: the watch over a build on trial.
//!
//! A window that took over and made itself the installed build (`takeover::Child`) starts this in a transient unit of its
//! own, with one end of a socket as its standard input, instead of writing `C` to the old window itself. The window owns
//! the state "confirmed"; the guard only hears it, as bytes:
//! - [`ARM`], carrying the window's end of the old window's stream (`hand`). The guard writes `C` to the old window on
//!   it and answers [`TOLD`]. So the one act that lets the old window go is the guard's, and the guard owns a failure
//!   from that act on: a window that dies before its `ARM` is sent leaves the old window with an end and no `C` (the old
//!   window brings it back), one that dies after it leaves the guard armed. There is no moment when `C` is written and
//!   nobody watches.
//! - [`CONFIRMED`]: the build has proven itself (its sessions are settled and the user used it, or it left through its own
//!   door). The guard removes the failure record of this build, if any, and ends.
//! - The end of the stream after `ARM` and with no `CONFIRMED`: the window's process is gone without leaving. How it
//!   ended is what systemd says of its unit (`window_unit::watch_end`, watched from the guard's start): killed by the
//!   out-of-memory killer (the unit's `Result` is `oom-kill`) is no failure of the build, and nothing is taken back; any
//!   other end (a SIGKILL from KWin's "Terminate" or a stop that ran out of time, a panic, a crash, an exit with an
//!   error, or an end that could not be read) is. Then the
//!   guard takes the build back and starts the previous window (`rustam_update::handover::restore`), which says
//!   "rustam <id> did not start — still on <build>".
//!
//! Nothing here waits on a clock: the only events are the next byte, the end of the stream and systemd's word on the
//! unit. A guard that is stopped (the session ends) ends with its default signal action and does nothing.
use std::error::Error;
use std::io::{self, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use rustam_client::window_unit::{self, EndWatch, MainEnd};
use rustam_update::handover::{self, Verdict};
use rustam_update::layout::{self, Dirs, Lock};

/// The window hands the guard the old window's stream: from now on the guard is the one to bring a failure back.
pub const ARM: u8 = b'A';
/// The build is confirmed: the guard ends.
pub const CONFIRMED: u8 = b'K';
/// The guard's answer to `ARM`: it has written `C` to the old window.
pub const TOLD: u8 = b'T';

/// What the stream came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Heard {
    /// The window confirmed the build.
    Confirmed,
    /// The stream ended before `ARM`: the hand-over's supervisor owns that failure.
    Unarmed,
    /// The stream ended after `ARM`, unconfirmed: the window's process is gone on trial.
    Failed,
}

/// Reads the window's bytes until one decides; bytes it does not know are passed over (a later build may say more). An
/// `ARM` that carries the old window's stream is answered at once: `C` to the old window, then `TOLD` to the window.
pub(crate) fn listen(stream: &UnixStream) -> Heard {
    let mut armed = false;
    loop {
        match receive(stream) {
            Ok(None) | Err(_) => break,
            Ok(Some((CONFIRMED, _))) => return Heard::Confirmed,
            Ok(Some((ARM, old))) => {
                armed = true;
                if let Some(old) = old {
                    tell(&UnixStream::from(old), handover::COMMITTED);
                    tell(stream, TOLD);
                }
            }
            Ok(Some(_)) => {}
        }
    }
    if armed { Heard::Failed } else { Heard::Unarmed }
}

/// One byte to a peer that may be gone (the old window that left, the window that died): nothing to do about it.
fn tell(stream: &UnixStream, byte: u8) {
    if let Err(error) = (&*stream).write_all(&[byte]) && !matches!(error.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset) {
        eprintln!("rustam: guard: the byte {}: {error}", byte as char);
    }
}

/// The window's side of `ARM` (`takeover::Child`): the guard gets `old` (the window's end of the old window's stream)
/// with the byte, and the call returns once the guard says it has written `C` there. `Err`: the guard is gone before
/// it said so (it never ran, or was stopped); the window then writes `C` itself, with no guard behind it (a second `C`
/// after the guard's is read by nobody: the old window leaves at the first).
pub(crate) fn hand(guard: &UnixStream, old: &UnixStream) -> Result<(), String> {
    send(guard, ARM, old.as_fd()).map_err(|e| format!("handing the old window's stream to the guard: {e}"))?;
    match receive(guard) {
        Ok(Some((TOLD, _))) => Ok(()),
        Ok(Some((other, _))) => Err(format!("the guard answered {other:#04x}")),
        Ok(None) => Err("the guard ended before it told the old window".into()),
        Err(e) => Err(format!("the guard's answer: {e}")),
    }
}

/// Room for the control message of one descriptor, aligned as `cmsghdr` wants.
type Control = [u64; 8];

/// `byte` with `fd` as `SCM_RIGHTS`: the peer receives its own copy of the descriptor with the byte, in one message.
fn send(stream: &UnixStream, byte: u8, fd: BorrowedFd<'_>) -> io::Result<()> {
    let mut data = [byte];
    let mut iov = libc::iovec { iov_base: data.as_mut_ptr().cast(), iov_len: 1 };
    let mut control: Control = [0; 8];
    // SAFETY: `msghdr` is plain data; every pointer in it points into this frame and lives for the call. The control
    // buffer is aligned for `cmsghdr` and larger than `CMSG_SPACE` of one descriptor, so the first header is inside it.
    unsafe {
        let space = libc::CMSG_SPACE(size_of::<RawFd>() as u32) as usize;
        debug_assert!(space <= size_of::<Control>());
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        let header = libc::CMSG_FIRSTHDR(&msg);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(header).cast::<RawFd>(), fd.as_raw_fd());
        loop {
            if libc::sendmsg(stream.as_raw_fd(), &msg, libc::MSG_NOSIGNAL) >= 0 { return Ok(()) }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted { return Err(error) }
        }
    }
}

/// One byte of the stream and the descriptor it carried, if any (taken with close-on-exec); `None` at the end.
fn receive(stream: &UnixStream) -> io::Result<Option<(u8, Option<OwnedFd>)>> {
    let mut data = [0u8];
    let mut iov = libc::iovec { iov_base: data.as_mut_ptr().cast(), iov_len: 1 };
    let mut control: Control = [0; 8];
    // SAFETY: as in `send`; the kernel writes at most `msg_controllen` bytes of control data, and each descriptor it
    // passed is owned here exactly once (the first is kept, any other is closed).
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = size_of::<Control>() as _;
        let read = loop {
            let read = libc::recvmsg(stream.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC);
            if read >= 0 { break read }
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::Interrupted => {}
                io::ErrorKind::ConnectionReset => return Ok(None),
                _ => return Err(error),
            }
        };
        let mut carried = None;
        let mut header = libc::CMSG_FIRSTHDR(&msg);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let count = ((*header).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / size_of::<RawFd>();
                for n in 0..count {
                    let fd = OwnedFd::from_raw_fd(std::ptr::read_unaligned(libc::CMSG_DATA(header).cast::<RawFd>().add(n)));
                    if carried.is_none() { carried = Some(fd) }
                }
            }
            header = libc::CMSG_NXTHDR(&msg, header);
        }
        Ok((read > 0).then_some((data[0], carried)))
    }
}

/// A stand-in guard for tests of the window's side: it answers `ARM` as `listen` does and hands on every byte it hears,
/// until the end of the stream (then the receiver ends too).
#[cfg(test)]
pub(crate) fn play(stream: UnixStream) -> std::sync::mpsc::Receiver<u8> {
    let (heard, bytes) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some((byte, old))) = receive(&stream) {
            if byte == ARM && let Some(old) = old {
                tell(&UnixStream::from(old), handover::COMMITTED);
                tell(&stream, TOLD);
            }
            if heard.send(byte).is_err() { break }
        }
    });
    bytes
}

/// The reason the toast of the way back gives.
const WHY: &str = "closed unexpectedly after it had started";

/// Whose the end of a window on trial is.
#[derive(Debug, PartialEq, Eq)]
enum Blame {
    /// Not the build's: nothing is taken back. The phrase says how it ended.
    Outside(String),
    /// The build's (or not to be told): it is taken back. The phrase says how it ended.
    Build(String),
}

/// What the end of the window's unit says of the build. Only an out-of-memory kill is not its doing, and systemd, which
/// owns the unit, tells it apart: the unit's `Result` is `oom-kill`. A plain SIGKILL is the build's: KWin's "Terminate"
/// for a window that does not respond sends it, and so does a stop that ran out of time (the program hung). A panic
/// aborts or exits with an error, a crash is another signal. An end that could not be read counts as the build's, as
/// before the end was read at all.
fn blame(end: Result<MainEnd, String>) -> Blame {
    match end {
        Ok(MainEnd { result, .. }) if result == window_unit::OOM_KILL => Blame::Outside("the system ran out of memory and killed it".into()),
        Ok(MainEnd { code: window_unit::KILLED, status: libc::SIGKILL, .. }) => Blame::Build("it was killed with SIGKILL (it did not respond, or was ended from outside)".into()),
        Ok(MainEnd { code: window_unit::KILLED, status, .. }) => Blame::Build(format!("killed by signal {status}")),
        Ok(MainEnd { code: 3, status, .. }) => Blame::Build(format!("crashed with signal {status}")),
        Ok(MainEnd { status, .. }) => Blame::Build(format!("exited with code {status}")),
        Err(why) => Blame::Build(format!("its end could not be read: {why}")),
    }
}

/// The watch over the end of the window's unit, set before anything is heard: the window is alive then, so systemd's word
/// on its end is not missed even though the unit is collected right after it.
fn watch(unit: &str) -> Result<EndWatch, String> {
    if unit.is_empty() { return Err("the window's unit is not known".into()) }
    window_unit::watch_end(&window_unit::connect()?, unit)
}

pub fn run(args: &[String]) -> Result<(), Box<dyn Error>> {
    let [id, unit] = args else { return Err("--guard is how a new build is watched on trial; it is not a command".into()) };
    let stream = crate::takeover::dup_socket(0).map_err(|_| "--guard is how a new build is watched on trial; it is not a command")?;
    let dirs = Dirs::from_env(&rustam_update::app::RUSTAM, &|name| std::env::var_os(name))?;
    let end = watch(unit);
    match listen(&stream) {
        Heard::Unarmed => Ok(()),
        Heard::Confirmed => {
            let lock = Lock::take(&dirs)?;
            if layout::clear_failed(&dirs, &lock)? { eprintln!("rustam: guard: {id} is confirmed; the record of the build that failed before it is removed"); }
            // A confirmed build is no longer one that waits to be started (its switch removed the record already).
            layout::clear_pending(&dirs, &lock, Some(id))?;
            Ok(())
        }
        Heard::Failed => match blame(end.and_then(EndWatch::wait)) {
            Blame::Outside(how) => {
                eprintln!("rustam: guard: the window of {id} ({unit}) ended before it was confirmed: {how}; that is no failure of the build, and nothing is taken back");
                Ok(())
            }
            Blame::Build(how) => {
                eprintln!("rustam: guard: the window of {id} ({unit}) ended before it was confirmed: {how}");
                let unit = Some(unit.clone()).filter(|unit| !unit.is_empty());
                let why = format!("{WHY} ({how})");
                match crate::takeover::way_back_windows(id, unit, why) {
                    Ok(mut windows) => go_back(&dirs, id, &mut windows),
                    Err(why) => go_back(&dirs, id, &mut NoWindows(why)),
                }
            }
        },
    }
}

/// Takes build `id` back and starts the window of the build that is current again through `windows`. The taking back
/// and the record need no session bus: they are done first, always; only the window needs it.
fn go_back(dirs: &Dirs, id: &str, windows: &mut dyn handover::Windows) -> Result<(), Box<dyn Error>> {
    let verdict = handover::restore(dirs, id, crate::takeover::READY_DEADLINE, windows, &mut |line| eprintln!("rustam: guard: {line}"));
    match verdict {
        Verdict::Returned { .. } | Verdict::TookOver | Verdict::TookOverNotInstalled | Verdict::Closed => Ok(()),
        Verdict::Lost { why } => Err(why.into()),
    }
}

/// The windows of a guard that has no session bus (or no systemd on it): nothing can be started, and why goes to the
/// journal with the verdict.
struct NoWindows(String);

impl handover::Windows for NoWindows {
    fn start(&mut self, _: &std::path::Path, _: std::os::fd::OwnedFd, _: Option<&str>, _: bool) -> Result<String, String> { Err(self.0.clone()) }
    fn stop(&mut self, _: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    /// What `listen` makes of `bytes` written by a window that then ends.
    fn heard(bytes: &[u8]) -> Heard {
        let (mut window, guard) = UnixStream::pair().unwrap();
        window.write_all(bytes).unwrap();
        drop(window);
        listen(&guard)
    }

    #[test]
    fn the_guard_acts_only_on_an_end_after_arm_without_confirmed() {
        assert_eq!(heard(b""), Heard::Unarmed, "the window died before it handed the stream over: the old window brings it back");
        assert_eq!(heard(b"A"), Heard::Failed);
        assert_eq!(heard(b"AK"), Heard::Confirmed);
        assert_eq!(heard(b"K"), Heard::Confirmed, "confirmed before the guard was armed");
        assert_eq!(heard(b"AxyA"), Heard::Failed, "unknown bytes are passed over");
        assert_eq!(heard(b"Kxx"), Heard::Confirmed, "nothing after the word counts");
    }

    /// The three ends of one take-over: the old window's stream (`old`, what the old window reads), the window's end of it,
    /// and the guard's socket (window's end, guard's end).
    fn ends() -> (UnixStream, UnixStream, UnixStream, UnixStream) {
        let (old, window_marks) = UnixStream::pair().unwrap();
        let (window_guard, guard) = UnixStream::pair().unwrap();
        (old, window_marks, window_guard, guard)
    }

    #[test]
    fn a_window_that_dies_right_after_it_handed_the_stream_over_is_the_guards_and_the_old_window_hears_c() {
        // The window sends ARM with its end of the old window's stream and dies before anything else (the race of upd2:
        // C written, the guard not yet armed). The guard still writes C to the old window, and is the one to bring the
        // failure back; the old window, which leaves at C, does not.
        let (mut old, window_marks, window_guard, guard) = ends();
        send(&window_guard, ARM, window_marks.as_fd()).unwrap();
        drop(window_marks);
        drop(window_guard);
        assert_eq!(listen(&guard), Heard::Failed, "the guard owns it");
        let mut got = Vec::new();
        old.read_to_end(&mut got).unwrap();
        assert_eq!(got, b"C", "the old window was let go by the guard's own C, and once");
    }

    #[test]
    fn a_window_that_dies_before_it_handed_the_stream_over_is_the_old_windows() {
        let (mut old, window_marks, window_guard, guard) = ends();
        drop(window_marks);
        drop(window_guard);
        assert_eq!(listen(&guard), Heard::Unarmed, "the guard does nothing");
        let mut got = Vec::new();
        old.read_to_end(&mut got).unwrap();
        assert!(got.is_empty(), "the old window sees the end with no C and brings the old build back: {got:?}");
    }

    #[test]
    fn hand_returns_once_the_guard_has_told_the_old_window_and_fails_when_the_guard_is_gone() {
        let (mut old, window_marks, window_guard, guard) = ends();
        let listener = std::thread::spawn(move || listen(&guard));
        hand(&window_guard, &window_marks).unwrap();
        let mut c = [0u8];
        old.read_exact(&mut c).unwrap();
        assert_eq!(&c, b"C", "C is there when `hand` returns");
        (&window_guard).write_all(&[CONFIRMED]).unwrap();
        assert_eq!(listener.join().unwrap(), Heard::Confirmed);
        // A guard that is gone: the window is told, and writes C itself.
        let (_old, window_marks, window_guard, guard) = ends();
        drop(guard);
        assert!(hand(&window_guard, &window_marks).is_err());
    }

    #[test]
    fn only_an_out_of_memory_kill_is_not_the_builds_doing() {
        let told = |code, status, result: &str| blame(Ok(MainEnd { code, status, result: result.into() }));
        let end = |code, status| told(code, status, "signal");
        assert!(matches!(told(2, 9, "oom-kill"), Blame::Outside(_)), "systemd says the out-of-memory killer ended it");
        // Critic 6, B1: KWin's "Terminate" for a hung window and a stop that ran out of time are SIGKILL too.
        assert!(matches!(end(2, 9), Blame::Build(why) if why.contains("SIGKILL")), "a plain SIGKILL is taken back");
        assert!(matches!(told(2, 9, "timeout"), Blame::Build(_)), "a stop that ran out of time");
        assert!(matches!(told(2, 9, ""), Blame::Build(_)), "a result not told is no proof of memory");
        assert_eq!(end(2, 11), Blame::Build("killed by signal 11".into()));
        assert_eq!(end(3, 6), Blame::Build("crashed with signal 6".into()), "an abort that dumped core");
        assert_eq!(end(1, 101), Blame::Build("exited with code 101".into()), "a panic");
        assert!(matches!(blame(Err("no bus".into())), Blame::Build(why) if why.contains("no bus")), "unknown counts as before");
    }

    #[test]
    fn without_a_session_bus_the_build_is_still_taken_back_and_recorded() {
        let td = rustam_testdir::TestDir::new("guard", "no-bus");
        let dirs = Dirs::under(&rustam_update::app::RUSTAM, td.root());
        for id in ["old", "new"] { std::fs::create_dir_all(dirs.version(id)).unwrap(); }
        let lock = Lock::take(&dirs).unwrap();
        layout::switch(&dirs, &lock, "old").unwrap();
        layout::switch(&dirs, &lock, "new").unwrap();
        drop(lock);
        let lost = go_back(&dirs, "new", &mut NoWindows("the session bus: Failed to connect".into())).unwrap_err().to_string();
        assert!(lost.contains("Failed to connect"), "the reason goes to the journal: {lost}");
        assert_eq!(layout::current(&dirs).as_deref(), Some("old"), "the next start is the previous build");
        assert_eq!(layout::failed(&dirs).map(|record| record.id).as_deref(), Some("new"));
    }
}
