//! `rustam --guard <id> <unit>`: the watch over a build on trial.
//!
//! A window that took over and made itself the installed build (`takeover::Child`) starts this in a transient unit of its
//! own, with one end of a socket as its standard input, before it writes `C` to the old window. The window owns the state
//! "confirmed"; the guard only hears it, as bytes:
//! - [`ARM`]: written right after `C`. Before it, the old window still watches the hand-over and brings a failure back
//!   itself; an end of the stream before `ARM` is therefore nothing for the guard to do.
//! - [`CONFIRMED`]: the build has proven itself (its sessions are settled and the user used it, or it left through its own
//!   door). The guard removes the failure record of this build, if any, and ends.
//! - The end of the stream after `ARM` and with no `CONFIRMED`: the window's process is gone without leaving (a panic, a
//!   fatal signal, killed). The guard takes the build back and starts the previous window
//!   (`rustam_update::handover::restore`), which says "rustam <id> did not start — still on <build>".
//!
//! Nothing here waits on a clock: the only event is the next byte or the end of the stream. A guard that is stopped
//! (the session ends) ends with its default signal action and does nothing.
use std::error::Error;
use std::io::{self, Read};
use rustam_update::handover::{self, Verdict};
use rustam_update::layout::{self, Dirs, Lock};

/// The hand-over is over (`C` is written): from now on the guard is the one to bring a failure back.
pub const ARM: u8 = b'A';
/// The build is confirmed: the guard ends.
pub const CONFIRMED: u8 = b'K';

/// What the stream came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Heard {
    /// The window confirmed the build.
    Confirmed,
    /// The stream ended before `ARM`: the hand-over's supervisor owns that failure.
    Unarmed,
    /// The stream ended after `ARM`, unconfirmed: the build failed on trial.
    Failed,
}

/// Reads the window's bytes until one decides; bytes it does not know are passed over (a later build may say more).
pub(crate) fn listen(stream: &mut impl Read) -> Heard {
    let mut armed = false;
    let mut byte = [0u8];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) if byte[0] == CONFIRMED => return Heard::Confirmed,
            Ok(_) if byte[0] == ARM => armed = true,
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    if armed { Heard::Failed } else { Heard::Unarmed }
}

/// The reason the toast of the way back gives.
const WHY: &str = "closed unexpectedly after it had started";

pub fn run(args: &[String]) -> Result<(), Box<dyn Error>> {
    let [id, unit] = args else { return Err("--guard is how a new build is watched on trial; it is not a command".into()) };
    let mut stream = crate::takeover::dup_socket(0).map_err(|_| "--guard is how a new build is watched on trial; it is not a command")?;
    let dirs = Dirs::from_env(&rustam_update::app::RUSTAM, &|name| std::env::var_os(name))?;
    match listen(&mut stream) {
        Heard::Unarmed => Ok(()),
        Heard::Confirmed => {
            let lock = Lock::take(&dirs)?;
            if layout::clear_failed(&dirs, &lock)? { eprintln!("rustam: guard: {id} is confirmed; the record of the build that failed before it is removed"); }
            // A confirmed build is no longer one that waits to be started (its switch removed the record already).
            layout::clear_pending(&dirs, &lock, Some(id))?;
            Ok(())
        }
        Heard::Failed => {
            eprintln!("rustam: guard: the window of {id} ({unit}) ended before it was confirmed");
            let unit = Some(unit.clone()).filter(|unit| !unit.is_empty());
            match crate::takeover::way_back_windows(id, unit, WHY.to_owned()) {
                Ok(mut windows) => go_back(&dirs, id, &mut windows),
                Err(why) => go_back(&dirs, id, &mut NoWindows(why)),
            }
        }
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

    fn heard(bytes: &[u8]) -> Heard { listen(&mut &bytes[..]) }

    #[test]
    fn the_guard_acts_only_on_an_end_after_arm_without_confirmed() {
        assert_eq!(heard(b""), Heard::Unarmed, "the window died before C: the old window brings it back");
        assert_eq!(heard(b"A"), Heard::Failed);
        assert_eq!(heard(b"AK"), Heard::Confirmed);
        assert_eq!(heard(b"K"), Heard::Confirmed, "confirmed before the guard was armed");
        assert_eq!(heard(b"AxyA"), Heard::Failed, "unknown bytes are passed over");
        assert_eq!(heard(b"Kxx"), Heard::Confirmed, "nothing after the word counts");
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

    #[test]
    fn a_reset_stream_after_arm_is_a_failure() {
        use std::io::Write;
        let (mut window, mut guard) = std::os::unix::net::UnixStream::pair().unwrap();
        window.write_all(&[ARM]).unwrap();
        drop(window);
        assert_eq!(listen(&mut guard), Heard::Failed);
    }
}
