//! The old window's side of a hand-over to another build (`Command::HandOver`, asked by `rustam-ctl install`).
//!
//! `wl::window::leave` calls [`hand_over`] after the window is gone and the helpers are stopped, and before the claim of the
//! bus name is dropped. This module starts the target in a transient unit of its own (`rustam --take-over`, with a socket as
//! standard input: `rustam_update::handover::supervise` owns the marks and the order), lets the name go to it when it says it
//! is ready (`release`), and gives the outcome to the launch that asked. Nothing here decides how the new window starts
//! (that is `--take-over`).
use std::os::fd::OwnedFd;
use std::path::Path;
use std::time::Duration;
use rustam_client::window_unit::{self, Bus};
use rustam_update::handover::{self, Plan, Verdict, Windows};
use rustam_update::layout::{self, Dirs, Origin};
use crate::app::HandOverAsk;

/// How long the old window waits for the new one's "ready" mark. It bounds only that wait; the supervisor prints the
/// measured times (`hand-over: ... ready after N ms` in the journal of the window's unit), and the value is to be set from them.
pub const READY_DEADLINE: Duration = Duration::from_secs(30);

/// The variable the new window reads its activation token from (`take_activation_token` in `main.rs`).
const TOKEN: &str = "XDG_ACTIVATION_TOKEN";
/// The variable that tells a window started on the way back which build did not come up.
pub const FAILED: &str = "RUSTAM_TAKE_OVER_FAILED";

/// The variables that go to a new window besides the environment of this one: the token of the first start only (the
/// compositor honours it once), and, on the way back, the id of the build that did not come up.
fn extra_environment(token: Option<String>, failed: Option<&str>) -> Vec<(String, String)> {
    let mut extra = Vec::new();
    if let Some(token) = token.filter(|token| !token.is_empty()) { extra.push((TOKEN.to_owned(), token)); }
    if let Some(id) = failed { extra.push((FAILED.to_owned(), id.to_owned())); }
    extra
}

/// The unit names of the starts of one hand-over: they are made from the clock in seconds and the process id, so the
/// second start (the way back, possibly in the same second) gets a mark of its own.
fn unit_name(starts: u32) -> String {
    let name = window_unit::fresh_name();
    if starts == 0 { return name; }
    match name.strip_suffix(".service") {
        Some(stem) => format!("{stem}-back{starts}.service"),
        None => name,
    }
}

/// Starts and stops windows as transient units of the user's systemd (`rustam_client::window_unit`).
struct Units { connection: Bus, token: Option<String>, starts: u32 }

impl Windows for Units {
    fn start(&mut self, exe: &Path, socket: OwnedFd, failed: Option<&str>) -> Result<String, String> {
        let extra = extra_environment(self.token.take(), failed);
        let name = unit_name(self.starts);
        self.starts += 1;
        window_unit::start(&self.connection, &name, exe, &["--take-over"], &extra, socket).map(|unit| unit.name)
    }
    fn stop(&mut self, started: &str) {
        if let Err(error) = window_unit::stop(&self.connection, started) { eprintln!("rustam: hand-over: stopping {started}: {error}"); }
    }
}

/// The hand-over `ask` asked for: runs it to its end and gives its outcome to the launch that waits (`Ok`: the new build
/// took over; `Err`: it did not, and why). `token` is the activation token for the new window; `release` lets the bus name go
/// (`Leaving::release`). The caller drops the claim of the name after this returns, and the process ends.
pub fn hand_over(ask: HandOverAsk, token: Option<String>, release: &mut dyn FnMut() -> Result<(), String>) {
    let HandOverAsk { id, answer } = ask;
    let outcome = match run(&id, token, release) {
        Ok(Verdict::TookOver) => Ok(()),
        Ok(Verdict::Returned { why }) => Err(why),
        Ok(Verdict::Lost { why }) => {
            eprintln!("rustam: hand-over: no window is left: {why}");
            Err(why)
        }
        Err(why) => {
            eprintln!("rustam: hand-over: {why}");
            Err(why)
        }
    };
    if let Some(answer) = answer { answer.give(outcome); }
}

/// The supervisor's verdict, or why it could not start.
fn run(id: &str, token: Option<String>, release: &mut dyn FnMut() -> Result<(), String>) -> Result<Verdict, String> {
    let dirs = Dirs::from_env(&|name| std::env::var_os(name)).map_err(|e| e.to_string())?;
    let own_exe = std::env::current_exe().map_err(|e| format!("this program: {e}"))?;
    let own = layout::origin(&dirs, &own_exe);
    let own_id = match &own { Origin::Managed { id, .. } => Some(id.as_str()), Origin::Outside => None };
    let connection = window_unit::connect()?;
    let mut windows = Units { connection, token, starts: 0 };
    let plan = Plan { dirs: &dirs, target: id, own_exe: &own_exe, own_id, deadline: READY_DEADLINE };
    Ok(handover::supervise(&plan, &mut windows, release, &mut |line| eprintln!("rustam: hand-over: {line}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_start_carries_the_token_and_the_way_back_names_the_build_that_failed() {
        assert_eq!(extra_environment(Some("t0k".into()), None), [("XDG_ACTIVATION_TOKEN".to_owned(), "t0k".to_owned())]);
        assert_eq!(extra_environment(None, Some("b-2")), [("RUSTAM_TAKE_OVER_FAILED".to_owned(), "b-2".to_owned())]);
        assert_eq!(extra_environment(Some("t0k".into()), Some("b-2")).len(), 2);
        assert!(extra_environment(None, None).is_empty());
        assert!(extra_environment(Some(String::new()), None).is_empty(), "an empty token is none");
    }

    #[test]
    fn two_starts_of_one_hand_over_never_share_a_unit_name() {
        let (first, back) = (unit_name(0), unit_name(1));
        assert_ne!(first, back);
        assert!(first.starts_with("app-rustam-") && first.ends_with(".service"));
        assert!(back.starts_with("app-rustam-") && back.ends_with("-back1.service"), "{back}");
    }
}
