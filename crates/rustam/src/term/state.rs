//! The states of one terminal view and the pure rules that move between them.

use crate::i18n::{tr, tr_key, tr_known, trf};
use rustam_proto::ProgramState;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneState {
    Connecting,
    /// The snapshot is coming; input waits in a queue.
    Snapshot,
    Live,
    /// The session is open in another window (this connection stayed an observer).
    Busy,
    /// Another window took the view.
    Evicted,
    TooSlow,
    Closed(String),
    Refused(String),
    PeerNewer,
    Ended(ProgramState),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ev {
    Welcome,
    SnapshotEnd,
    Busy,
    Refused(String),
    Evicted,
    TooSlow,
    Closing,
    Program(ProgramState),
    Closed(String),
    PeerNewer,
    Reconnect,
}

fn dead(state: &PaneState) -> bool {
    use PaneState as S;
    matches!(
        state,
        S::Busy | S::Evicted | S::TooSlow | S::Closed(_) | S::Refused(_) | S::PeerNewer
    )
}

/// Only `Reconnect` leaves a dead state: the socket closing after a reason must not replace the reason.
/// `Ended` keeps its text when the socket closes after the end of the program.
pub fn next(state: &PaneState, ev: &Ev) -> PaneState {
    use PaneState as S;
    if *ev == Ev::Reconnect {
        return S::Connecting;
    }
    if dead(state) {
        return state.clone();
    }
    match (state, ev) {
        (_, Ev::Refused(r)) => S::Refused(r.clone()),
        (_, Ev::PeerNewer) => S::PeerNewer,
        (_, Ev::Evicted) => S::Evicted,
        (_, Ev::TooSlow) => S::TooSlow,
        (S::Ended(_), Ev::Closed(_) | Ev::Closing) => state.clone(),
        (_, Ev::Closed(r)) => S::Closed(r.clone()),
        (_, Ev::Closing) => S::Closed(tr_key("the session is closing").into()),
        (S::Connecting, Ev::Welcome) => S::Snapshot,
        (S::Snapshot, Ev::SnapshotEnd) => S::Live,
        (S::Connecting | S::Snapshot, Ev::Busy) => S::Busy,
        (S::Ended(_), Ev::Program(ProgramState::Running)) => S::Live,
        (S::Live | S::Ended(_), Ev::Program(p)) if *p != ProgramState::Running => S::Ended(p.clone()),
        _ => state.clone(),
    }
}

/// `Some(take)` when Enter on the label starts a new connection (`take` = the "take it" flag). "Connecting…" and
/// "Loading…" are left by Enter too, as "Disconnected" is: a session that accepted the connection and says nothing
/// would hold the node there for good. That new connection asks what the waiting one asked (`asked`).
pub fn enter_action(state: &PaneState, asked: bool) -> Option<bool> {
    use PaneState as S;
    match state {
        S::Busy | S::Evicted => Some(true),
        S::TooSlow | S::Closed(_) => Some(false),
        S::Connecting | S::Snapshot => Some(asked),
        _ => None,
    }
}

/// The label for the state; `None` when nothing needs saying. `end_shown_outside`: the window shows the end of the
/// program itself (the hub's strip "Session ended" stands over the screen of an exited program, also one that left
/// processes behind), so that end is not said again here; asking to close and a lost connection are the node's to say.
pub fn status_text(state: &PaneState, end_shown_outside: bool) -> Option<String> {
    use PaneState as S;
    Some(match state {
        S::Ended(ProgramState::Exited { .. } | ProgramState::Leftover) if end_shown_outside => return None,
        S::Connecting => tr("Connecting…").into_owned(),
        S::Snapshot => tr("Loading…").into_owned(),
        S::Live => return None,
        S::Busy => tr("The session is open in another window. Press Enter to take it here").into_owned(),
        S::Evicted => tr("The session was taken by another window. Press Enter to take it back").into_owned(),
        S::TooSlow => tr("Disconnected: the window could not keep up with the output. Press Enter to reconnect").into_owned(),
        S::Closed(reason) => trf("Disconnected: {0}. Press Enter to reconnect", &[&tr_known(reason)]),
        S::Refused(reason) => trf("The session refused: {0}", &[reason]),
        S::PeerNewer => tr("The session was started by a newer version").into_owned(),
        S::Ended(ProgramState::Exited { code: Some(n), .. }) => trf("Session exited with code {0}", &[&n]),
        S::Ended(ProgramState::Exited { code: None, signal: Some(s) }) => {
            trf("Session killed by signal {0}", &[&s])
        }
        S::Ended(ProgramState::Exited { .. }) => tr("Session ended").into_owned(),
        S::Ended(ProgramState::CloseRequested) => tr("The session was asked to close").into_owned(),
        S::Ended(ProgramState::Leftover) => tr("Processes left").into_owned(),
        S::Ended(ProgramState::Running) => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use PaneState as S;

    fn exited(code: i32) -> ProgramState {
        ProgramState::Exited { code: Some(code), signal: None }
    }

    #[test]
    fn welcome_and_snapshot_end_make_live() {
        assert_eq!(next(&S::Connecting, &Ev::Welcome), S::Snapshot);
        assert_eq!(next(&S::Snapshot, &Ev::SnapshotEnd), S::Live);
        assert_eq!(next(&S::Live, &Ev::Welcome), S::Live);
        assert_eq!(next(&S::Connecting, &Ev::SnapshotEnd), S::Connecting);
    }

    #[test]
    fn busy_refused_and_newer_peer() {
        assert_eq!(next(&S::Connecting, &Ev::Busy), S::Busy);
        assert_eq!(next(&S::Live, &Ev::Busy), S::Live);
        assert_eq!(next(&S::Connecting, &Ev::Refused("x".into())), S::Refused("x".into()));
        assert_eq!(next(&S::Live, &Ev::Refused("x".into())), S::Refused("x".into()));
        assert_eq!(next(&S::Connecting, &Ev::PeerNewer), S::PeerNewer);
    }

    #[test]
    fn eviction_too_slow_closing_and_socket_close() {
        assert_eq!(next(&S::Live, &Ev::Evicted), S::Evicted);
        assert_eq!(next(&S::Live, &Ev::TooSlow), S::TooSlow);
        assert!(matches!(next(&S::Live, &Ev::Closing), S::Closed(_)));
        assert_eq!(next(&S::Live, &Ev::Closed("eof".into())), S::Closed("eof".into()));
        // The socket closing after the reason keeps the reason.
        for reason in [S::Busy, S::Evicted, S::TooSlow, S::Refused("r".into()), S::PeerNewer, S::Closed("a".into())] {
            assert_eq!(next(&reason, &Ev::Closed("eof".into())), reason);
            assert_eq!(next(&reason, &Ev::Closing), reason);
        }
    }

    #[test]
    fn program_state_ends_and_resumes() {
        assert_eq!(next(&S::Live, &Ev::Program(exited(3))), S::Ended(exited(3)));
        assert_eq!(next(&S::Ended(exited(3)), &Ev::Program(ProgramState::Leftover)), S::Ended(ProgramState::Leftover));
        assert_eq!(next(&S::Ended(exited(3)), &Ev::Program(ProgramState::Running)), S::Live);
        assert_eq!(next(&S::Live, &Ev::Program(ProgramState::Running)), S::Live);
        assert_eq!(next(&S::Snapshot, &Ev::Program(exited(1))), S::Snapshot);
        // The screen stays after the socket closes behind an ended program.
        assert_eq!(next(&S::Ended(exited(3)), &Ev::Closed("eof".into())), S::Ended(exited(3)));
    }

    #[test]
    fn reconnect_leaves_every_state() {
        for s in [S::Busy, S::Evicted, S::TooSlow, S::Closed("a".into()), S::Refused("r".into()), S::PeerNewer, S::Live] {
            assert_eq!(next(&s, &Ev::Reconnect), S::Connecting);
        }
    }

    #[test]
    fn enter_and_labels() {
        assert_eq!(enter_action(&S::Busy, false), Some(true));
        assert_eq!(enter_action(&S::Evicted, false), Some(true));
        assert_eq!(enter_action(&S::TooSlow, true), Some(false));
        assert_eq!(enter_action(&S::Closed("a".into()), true), Some(false));
        assert_eq!(enter_action(&S::Live, false), None);
        assert_eq!(enter_action(&S::Refused("r".into()), false), None);
        assert!(status_text(&S::Live, false).is_none());
        assert!(status_text(&S::Ended(exited(7)), false).unwrap().contains("code 7"));
        assert!(status_text(&S::Ended(ProgramState::CloseRequested), false).unwrap().contains("close"));
        assert!(status_text(&S::Ended(ProgramState::Leftover), false).unwrap().contains("Processes"));
        assert!(status_text(&S::PeerNewer, false).unwrap().contains("newer version"));
    }

    /// A2-22: a session that accepted the connection and says nothing does not hold the node: Enter on "Connecting…"
    /// or "Loading…" connects again, asking what the waiting connection asked.
    #[test]
    fn enter_leaves_connecting_and_loading() {
        assert_eq!(enter_action(&S::Connecting, false), Some(false));
        assert_eq!(enter_action(&S::Snapshot, false), Some(false));
        assert_eq!(enter_action(&S::Connecting, true), Some(true));
        assert_eq!(enter_action(&S::Snapshot, true), Some(true));
    }

    /// In the hub the strip "Session ended" says that the program exited: the node's line does not say it twice. A lost
    /// connection to a living session and the other ends are still the node's line.
    #[test]
    fn an_exit_shown_by_the_window_is_not_said_again() {
        assert_eq!(status_text(&S::Ended(exited(0)), true), None);
        assert_eq!(status_text(&S::Ended(ProgramState::Exited { code: None, signal: Some(9) }), true), None);
        assert!(status_text(&S::Closed("eof".into()), true).unwrap().starts_with("Disconnected: eof"));
        assert!(status_text(&S::TooSlow, true).unwrap().starts_with("Disconnected"));
        // A program that left processes behind ended too: the window's strip says it, over the last line of the screen.
        assert_eq!(status_text(&S::Ended(ProgramState::Leftover), true), None);
        assert!(status_text(&S::Ended(ProgramState::Leftover), false).unwrap().contains("Processes"), "the --attach window says it");
        assert!(status_text(&S::Ended(ProgramState::CloseRequested), true).unwrap().contains("close"));
        assert!(status_text(&S::Ended(exited(3)), false).unwrap().contains("code 3"), "the --attach window says it");
    }
}
