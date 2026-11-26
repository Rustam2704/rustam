//! The debug journal of timings: with `RUSTAM_TIMING` in the environment every mark is one line on stderr, the
//! milliseconds since the window's start and what happened; without it nothing is written and a mark costs one load.
use std::sync::OnceLock;
use std::time::Instant;

/// The start of the clock and whether the journal is on, settled at the first mark (or `start`).
fn clock() -> &'static (Instant, bool) {
    static CLOCK: OnceLock<(Instant, bool)> = OnceLock::new();
    CLOCK.get_or_init(|| (Instant::now(), std::env::var_os("RUSTAM_TIMING").is_some()))
}

/// The clock starts here (the window's `main`), not at the first mark.
pub fn start() { clock(); }

pub fn on() -> bool { clock().1 }

/// The parts of one piece of work, each the milliseconds since the part before it; nothing is read while the journal is off.
pub struct Laps { last: Option<Instant>, parts: Vec<(&'static str, f64)> }
impl Laps {
    pub fn new() -> Self { Self { last: on().then(Instant::now), parts: Vec::new() } }
    pub fn lap(&mut self, name: &'static str) {
        let Some(last) = self.last else { return };
        let now = Instant::now();
        self.parts.push((name, (now - last).as_secs_f64() * 1000.0));
        self.last = Some(now);
    }
    /// One line of the journal: `what` and its parts.
    pub fn mark(&self, what: &str) {
        if self.last.is_none() { return; }
        let parts: Vec<String> = self.parts.iter().map(|(name, ms)| format!("{name} {ms:.2}")).collect();
        mark(format_args!("{what}: {}", parts.join(", ")));
    }
}

/// The time this thread has run on a processor, milliseconds (`CLOCK_THREAD_CPUTIME_ID`). Against the wall time of a
/// piece of work it tells the work from the wait: a frame that took long on the wall but little here waited for a
/// processor (a busy machine), not for its own work.
pub fn cpu_ms() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is a valid, writable timespec for the call's duration.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut ts) } != 0 { return 0.0; }
    ts.tv_sec as f64 * 1000.0 + ts.tv_nsec as f64 / 1_000_000.0
}

/// One line of the journal, when it is on.
pub fn mark(what: std::fmt::Arguments<'_>) {
    let (start, on) = clock();
    if *on { eprintln!("rustam-timing {:9.1} {what}", start.elapsed().as_secs_f64() * 1000.0); }
}
