//! The window's time: the one owner of "now" and of the wait for the next due time. It goes on while the machine sleeps
//! (`CLOCK_BOOTTIME`). `Instant` (`CLOCK_MONOTONIC`) stops in sleep, and so did a wait of the loop by a timeout: after a
//! night's sleep a due time that came while the machine slept (a reset of the limits, the usage ring every 5 minutes,
//! a toast's end) was late by the whole sleep. Now every time the window keeps is an `Instant` of this clock (`now`):
//! read in the loop once per pass (`Cx::now`), and waited for by a timer of `CLOCK_BOOTTIME` (`Wake`), which the kernel
//! counts through sleep and which fires at the wake-up when its time came while the machine slept.
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The tie of `Instant`s of this clock to `CLOCK_BOOTTIME`: at `at` the boot time was `boot`. An `Instant` of this clock
/// is `at` plus the boot time gone since; between two readings it moves as `Instant` does, and by the whole sleep after
/// one. Pure, so the tests give it the readings of both clocks.
#[derive(Clone, Copy, Debug)]
pub struct Tie { at: Instant, boot: Duration }
impl Tie {
    pub fn new(at: Instant, boot: Duration) -> Self { Self { at, boot } }
    /// The `Instant` of this clock at the boot time `boot`.
    pub fn instant(&self, boot: Duration) -> Instant { self.at + boot.saturating_sub(self.boot) }
    /// The boot time at the `Instant` `at` of this clock (for the timer that waits for it).
    pub fn boot_of(&self, at: Instant) -> Duration {
        if at >= self.at { self.boot + (at - self.at) } else { self.boot.saturating_sub(self.at - at) }
    }
    /// A time another part keeps by `Instant` itself (the terminal's synchronized update, `rustam_term`), told in this
    /// clock: `mono` and `boot` are read together, their gap since the tie is the sleep.
    /// The sleep is counted in whole milliseconds: two clocks read one after the other differ by far less, so without a
    /// sleep the time comes back as it was.
    pub fn of_monotonic(&self, at: Instant, mono: Instant, boot: Duration) -> Instant {
        let slept = self.instant(boot).saturating_duration_since(mono);
        at + Duration::from_millis(u64::try_from(slept.as_millis()).unwrap_or(u64::MAX))
    }
}

/// `CLOCK_BOOTTIME`: the time since the machine started, sleep included.
pub fn boot_time() -> Duration {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a valid, writable timespec for the call's duration; CLOCK_BOOTTIME is known to every kernel the
    // window runs on (Linux 2.6.39+), so the call does not fail.
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &raw mut ts) };
    Duration::new(ts.tv_sec.max(0) as u64, ts.tv_nsec.clamp(0, 999_999_999) as u32)
}

/// The process's tie, made at the first reading.
fn tie() -> &'static Tie {
    static TIE: OnceLock<Tie> = OnceLock::new();
    TIE.get_or_init(|| Tie::new(Instant::now(), boot_time()))
}

/// Now, by the window's clock: what every due time of the window is measured against.
pub fn now() -> Instant { tie().instant(boot_time()) }

/// An `Instant` read from `Instant::now` by another part (`rustam_term`'s synchronized update), in the window's clock.
pub fn of_monotonic(at: Instant) -> Instant { tie().of_monotonic(at, Instant::now(), boot_time()) }

/// The loop's wait for the next due time: a timer of `CLOCK_BOOTTIME` set to its absolute boot time, a source of the
/// loop (`fd` readable when it fired). The loop's own timeout is not used for it: that one stops in sleep.
pub struct Wake { fd: OwnedFd }
impl Wake {
    pub fn new() -> io::Result<Self> {
        // SAFETY: plain syscall; a valid descriptor or -1 comes back.
        let fd = unsafe { libc::timerfd_create(libc::CLOCK_BOOTTIME, libc::TFD_NONBLOCK | libc::TFD_CLOEXEC) };
        if fd < 0 { return Err(io::Error::last_os_error()); }
        // SAFETY: `fd` was just made and is owned by no one else.
        Ok(Self { fd: unsafe { OwnedFd::from_raw_fd(fd) } })
    }
    /// The descriptor the loop watches (a second handle on the same timer).
    pub fn source(&self) -> io::Result<OwnedFd> { self.fd.try_clone() }
    /// Set the timer to `at` (an `Instant` of this clock), or stop it. A time already past fires at once.
    pub fn arm(&self, at: Option<Instant>) -> io::Result<()> {
        let value = match at {
            // A zero `it_value` would stop the timer: a time at or before the boot is the least that is not zero.
            Some(at) => tie().boot_of(at).max(Duration::from_nanos(1)),
            None => Duration::ZERO,
        };
        let spec = libc::itimerspec {
            it_interval: libc::timespec { tv_sec: 0, tv_nsec: 0 },
            it_value: libc::timespec { tv_sec: value.as_secs() as libc::time_t, tv_nsec: value.subsec_nanos().into() },
        };
        // SAFETY: a timer descriptor this value owns and a valid itimerspec; the old value is not asked for.
        let rc = unsafe { libc::timerfd_settime(self.fd.as_raw_fd(), libc::TFD_TIMER_ABSTIME, &raw const spec, std::ptr::null_mut()) };
        if rc < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }
    /// The count of a fired timer read off its descriptor, so it is not readable any more.
    pub fn clear(fd: &OwnedFd) {
        let mut count = [0u8; 8];
        // SAFETY: a valid descriptor and a writable buffer of 8 bytes; a timer not fired answers EAGAIN, which is fine.
        unsafe { libc::read(fd.as_raw_fd(), count.as_mut_ptr().cast(), count.len()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The clocks are given: an hour of sleep moves the boot time and not `Instant`. A time 5 minutes ahead (the usage
    /// ring) is due at the wake-up, and the timer set to its boot time has fired by then; by `Instant` alone it was still
    /// 5 minutes away.
    #[test]
    fn a_time_that_came_while_the_machine_slept_is_due_at_the_wake_up() {
        let (mono, boot) = (Instant::now(), Duration::from_secs(1000));
        let tie = Tie::new(mono, boot);
        let start = tie.instant(boot);
        assert_eq!(start, mono);
        let ring = start + Duration::from_secs(300);
        let armed = tie.boot_of(ring);
        assert_eq!(armed, Duration::from_secs(1300));
        // One second awake, an hour asleep.
        let (mono_after, boot_after) = (mono + Duration::from_secs(1), boot + Duration::from_secs(3601));
        assert!(mono_after < ring, "by Instant alone the ring is not due");
        let now = tie.instant(boot_after);
        assert!(now >= ring, "by the window's clock it is due");
        assert!(boot_after >= armed, "the timer of CLOCK_BOOTTIME has fired by the wake-up");
        assert_eq!(now - start, Duration::from_secs(3601));
        // A synchronized update of the terminal, 150 ms ahead by `Instant` after the sleep, is 150 ms ahead by this clock.
        let sync = mono_after + Duration::from_millis(150);
        assert_eq!(tie.of_monotonic(sync, mono_after, boot_after), now + Duration::from_millis(150));
        // Without a sleep, clocks read a few microseconds apart: the time stays as it was.
        assert_eq!(tie.of_monotonic(sync, mono_after, boot + Duration::from_secs(1) + Duration::from_micros(40)), sync);
        // Before the tie the boot time goes back by as much.
        if let Some(before) = mono.checked_sub(Duration::from_secs(10)) { assert_eq!(tie.boot_of(before), Duration::from_secs(990)); }
    }

    /// The real timer: set ahead it does not fire before its time and fires at it, set to nothing it does not, a time gone
    /// fires at once. Nothing here depends on how fast the machine is: "not before" is looked at on a time a minute ahead
    /// (a loaded machine took more than 20 ms between the arm and the look, and the timer had rightly fired), "at its time"
    /// is the clock read after the fire, which is never before the time set.
    #[test]
    fn the_wake_timer_fires_at_its_time() {
        let wake = Wake::new().unwrap();
        let fd = wake.source().unwrap();
        let readable = |ms: i32| {
            let mut poll = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd.
            unsafe { libc::poll(&raw mut poll, 1, ms) == 1 }
        };
        wake.arm(Some(now() + Duration::from_secs(60))).unwrap();
        assert!(!readable(0), "not before its time");
        let at = now() + Duration::from_millis(20);
        wake.arm(Some(at)).unwrap();
        assert!(readable(2000), "at its time");
        assert!(now() >= at, "and not before it");
        Wake::clear(&fd);
        assert!(!readable(0), "cleared");
        wake.arm(None).unwrap();
        assert!(!readable(50), "stopped");
        wake.arm(Some(now() - Duration::from_millis(5))).unwrap();
        assert!(readable(0) || readable(100), "a time gone fires at once");
    }
}
