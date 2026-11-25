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

/// One line of the journal, when it is on.
pub fn mark(what: std::fmt::Arguments<'_>) {
    let (start, on) = clock();
    if *on { eprintln!("rustam-timing {:9.1} {what}", start.elapsed().as_secs_f64() * 1000.0); }
}
