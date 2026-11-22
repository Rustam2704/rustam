use rustam_proto::{EndMode, ProgramState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    ProgramExited,
    KilledAll,
    Removed,
    ViewedAfterExit,
    Sigterm,
}

impl EndReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProgramExited => "ProgramExited",
            Self::KilledAll => "KilledAll",
            Self::Removed => "Removed",
            Self::ViewedAfterExit => "ViewedAfterExit",
            Self::Sigterm => "Sigterm",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub program: ProgramState,
    pub exit: Option<(Option<i32>, Option<i32>)>,
    pub job_empty: bool,
    pub view: bool,
    pub owner_end: Option<EndReason>,
    /// SIGTERM went out to the group on "end all": the grace period runs (or has run), a second "end all" or the
    /// expiry kills what is left.
    pub term_sent: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            program: ProgramState::Running,
            exit: None,
            job_empty: false,
            view: false,
            owner_end: None,
            term_sent: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    ProgramExit {
        code: Option<i32>,
        signal: Option<i32>,
        job_empty: bool,
    },
    JobPopulation(bool),
    ViewConnected,
    ViewDisconnected,
    End(EndMode),
    Remove,
    Sigterm,
    /// The grace period after SIGTERM to the group is over.
    GraceExpired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    StateChanged(ProgramState),
    Reply,
    Hangup,
    /// SIGTERM to every process of the group; the grace period starts.
    TermAll,
    KillAll,
    SnapshotAndClose(EndReason),
    Close(EndReason),
}

pub fn step(current: &State, event: Event) -> (State, Vec<Action>) {
    let mut next = current.clone();
    let mut actions = Vec::new();
    match event {
        Event::ProgramExit {
            code,
            signal,
            job_empty,
        } => {
            if next.exit.is_none() {
                next.exit = Some((code, signal));
                next.job_empty = job_empty;
                next.program = if job_empty {
                    ProgramState::Exited { code, signal }
                } else {
                    ProgramState::Leftover
                };
                actions.push(Action::StateChanged(next.program.clone()));
            }
        }
        Event::JobPopulation(populated) => {
            next.job_empty = !populated;
            if !populated
                && next.program == ProgramState::Leftover
                && let Some((code, signal)) = next.exit
            {
                next.program = ProgramState::Exited { code, signal };
                actions.push(Action::StateChanged(next.program.clone()));
            }
        }
        Event::ViewConnected => {
            next.view = true;
            if next.exit.is_some() && next.job_empty {
                actions.push(Action::SnapshotAndClose(
                    next.owner_end.unwrap_or(EndReason::ViewedAfterExit),
                ));
                return (next, actions);
            }
        }
        Event::ViewDisconnected => next.view = false,
        Event::End(EndMode::Close) => {
            if next.program == ProgramState::Running {
                next.owner_end = Some(EndReason::ProgramExited);
                next.program = ProgramState::CloseRequested;
                actions.push(Action::Hangup);
                actions.push(Action::StateChanged(next.program.clone()));
            } else {
                if next.exit.is_some() {
                    next.owner_end.get_or_insert(EndReason::ProgramExited);
                }
                actions.push(Action::Reply);
            }
        }
        Event::End(EndMode::All) => {
            next.owner_end = Some(EndReason::KilledAll);
            let gone = next.exit.is_some() && next.job_empty;
            if next.term_sent {
                // The owner insists during the grace period: no more waiting.
                actions.push(Action::KillAll);
            } else if !gone {
                next.term_sent = true;
                actions.push(Action::TermAll);
            }
            actions.push(Action::Reply);
        }
        Event::GraceExpired => {
            if next.term_sent && !(next.exit.is_some() && next.job_empty) {
                actions.push(Action::KillAll);
            }
        }
        Event::Remove => {
            if matches!(next.program, ProgramState::Exited { .. }) && next.job_empty {
                next.owner_end = Some(EndReason::Removed);
            } else {
                actions.push(Action::Reply);
            }
        }
        Event::Sigterm => {
            actions.push(Action::Close(EndReason::Sigterm));
            return (next, actions);
        }
    }
    if next.exit.is_some() && next.job_empty {
        if let Some(reason) = next.owner_end {
            actions.push(Action::Close(reason));
        } else if next.view {
            actions.push(Action::Close(EndReason::ProgramExited));
        }
    }
    (next, actions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exited(empty: bool) -> (State, Vec<Action>) {
        step(
            &State::default(),
            Event::ProgramExit {
                code: Some(3),
                signal: None,
                job_empty: empty,
            },
        )
    }

    #[test]
    fn waits_without_view_and_closes_after_view() {
        let (state, actions) = exited(true);
        assert_eq!(
            state.program,
            ProgramState::Exited {
                code: Some(3),
                signal: None
            }
        );
        assert_eq!(actions, vec![Action::StateChanged(state.program.clone())]);
        let (_, actions) = step(&state, Event::ViewConnected);
        assert_eq!(
            actions,
            vec![Action::SnapshotAndClose(EndReason::ViewedAfterExit)]
        );
    }

    #[test]
    fn leftover_then_empty_and_empty_before_exit() {
        let (state, actions) = exited(false);
        assert_eq!(state.program, ProgramState::Leftover);
        assert_eq!(actions, vec![Action::StateChanged(ProgramState::Leftover)]);
        let (state, actions) = step(&state, Event::JobPopulation(false));
        assert!(matches!(state.program, ProgramState::Exited { .. }));
        assert_eq!(actions, vec![Action::StateChanged(state.program.clone())]);
        let (empty, _) = step(&State::default(), Event::JobPopulation(false));
        assert!(exited_from(empty).0.job_empty);
    }

    fn exited_from(state: State) -> (State, Vec<Action>) {
        step(
            &state,
            Event::ProgramExit {
                code: Some(3),
                signal: None,
                job_empty: true,
            },
        )
    }

    #[test]
    fn close_once_and_waits_for_program() {
        let (state, actions) = step(&State::default(), Event::End(EndMode::Close));
        assert_eq!(
            actions,
            vec![
                Action::Hangup,
                Action::StateChanged(ProgramState::CloseRequested)
            ]
        );
        let (_, actions) = step(&state, Event::End(EndMode::Close));
        assert_eq!(actions, vec![Action::Reply]);
        assert_eq!(state.program, ProgramState::CloseRequested);
    }

    #[test]
    fn close_after_exit_replies_then_finishes_without_signal() {
        let (state, _) = exited(true);
        assert_eq!(
            step(&state, Event::End(EndMode::Close)).1,
            vec![Action::Reply, Action::Close(EndReason::ProgramExited)]
        );
        let (state, _) = exited(false);
        assert_eq!(
            step(&state, Event::End(EndMode::Close)).1,
            vec![Action::Reply]
        );
    }

    #[test]
    fn kill_all_in_exited_and_leftover() {
        let (state, _) = exited(true);
        let (_, actions) = step(&state, Event::End(EndMode::All));
        assert_eq!(actions, vec![Action::Reply, Action::Close(EndReason::KilledAll)]);
        let (state, _) = exited(false);
        let (next, actions) = step(&state, Event::End(EndMode::All));
        assert_eq!(actions, vec![Action::TermAll, Action::Reply]);
        assert!(next.term_sent);
        let (_, actions) = step(&next, Event::JobPopulation(false));
        assert!(actions.contains(&Action::Close(EndReason::KilledAll)));
    }

    #[test]
    fn kill_all_running_terms_first_and_waits_for_exit() {
        let (state, actions) = step(&State::default(), Event::End(EndMode::All));
        assert_eq!(actions, vec![Action::TermAll, Action::Reply]);
        assert_eq!(state.program, ProgramState::Running);
        assert_eq!(
            exited_from(state).1,
            vec![
                Action::StateChanged(ProgramState::Exited {
                    code: Some(3),
                    signal: None
                }),
                Action::Close(EndReason::KilledAll)
            ]
        );
    }

    #[test]
    fn grace_expiry_kills_what_is_left() {
        let (state, _) = step(&State::default(), Event::End(EndMode::All));
        assert_eq!(step(&state, Event::GraceExpired).1, vec![Action::KillAll]);
        // a leftover process after the program's exit is still killed
        let (state, _) = exited(false);
        let (state, _) = step(&state, Event::End(EndMode::All));
        assert_eq!(step(&state, Event::GraceExpired).1, vec![Action::KillAll]);
    }

    #[test]
    fn grace_expiry_after_the_group_emptied_does_nothing() {
        let (state, _) = step(&State::default(), Event::End(EndMode::All));
        let (state, actions) = exited_from(state);
        assert!(actions.contains(&Action::Close(EndReason::KilledAll)));
        assert!(!step(&state, Event::GraceExpired).1.contains(&Action::KillAll));
        // and without any "end all" the expiry is not a kill order
        assert_eq!(step(&State::default(), Event::GraceExpired).1, vec![]);
    }

    #[test]
    fn second_kill_all_during_grace_kills_at_once() {
        let (state, _) = step(&State::default(), Event::End(EndMode::All));
        assert_eq!(
            step(&state, Event::End(EndMode::All)).1,
            vec![Action::KillAll, Action::Reply]
        );
    }

    #[test]
    fn graceful_close_finishes_after_exit() {
        let (state, _) = step(&State::default(), Event::End(EndMode::Close));
        assert_eq!(
            exited_from(state).1,
            vec![
                Action::StateChanged(ProgramState::Exited {
                    code: Some(3),
                    signal: None
                }),
                Action::Close(EndReason::ProgramExited)
            ]
        );
    }

    #[test]
    fn remove_only_after_empty_exit() {
        assert_eq!(
            step(&State::default(), Event::Remove).1,
            vec![Action::Reply]
        );
        let (state, _) = exited(false);
        assert_eq!(step(&state, Event::Remove).1, vec![Action::Reply]);
        let (state, _) = exited(true);
        assert_eq!(
            step(&state, Event::Remove).1,
            vec![Action::Close(EndReason::Removed)]
        );
    }

    #[test]
    fn view_present_and_sigterm() {
        let (state, _) = step(&State::default(), Event::ViewConnected);
        assert_eq!(
            exited_from(state).1,
            vec![
                Action::StateChanged(ProgramState::Exited {
                    code: Some(3),
                    signal: None
                }),
                Action::Close(EndReason::ProgramExited)
            ]
        );
        assert_eq!(
            step(&State::default(), Event::Sigterm).1,
            vec![Action::Close(EndReason::Sigterm)]
        );
    }
}
