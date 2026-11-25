//! The early-failure breaker of `useVoice`: three early failures within ten seconds pause dictation until one
//! succeeds. The caller keeps one [`Breaker`] for all holds.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_millis(10_000);
const LIMIT: usize = 3;

#[derive(Debug, Default)]
struct State {
    failures: VecDeque<Instant>,
    /// The pause was already shown for this trip (`breakerTrippedLogged`).
    shown: bool,
    /// A known cause of the last failure (`lastExpectedHint`).
    hint: Option<String>,
}

/// Shared state between holds; cloning gives another handle to the same state.
#[derive(Clone, Debug, Default)]
pub struct Breaker(Arc<Mutex<State>>);

/// The breaker's answer to a new hold.
pub(crate) enum Gate {
    Open,
    /// Paused; the text to show the first time, `None` after that.
    Paused(Option<String>),
}

impl Breaker {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn check(&self) -> Gate {
        let mut s = self.state();
        let now = Instant::now();
        while s.failures.front().is_some_and(|t| now.duration_since(*t) > WINDOW) {
            s.failures.pop_front();
        }
        if s.failures.len() < LIMIT {
            s.shown = false;
            return Gate::Open;
        }
        if s.shown {
            return Gate::Paused(None);
        }
        s.shown = true;
        Gate::Paused(Some(match &s.hint {
            Some(hint) => format!("{hint} Voice input is paused for a moment."),
            None => "Voice input is failing repeatedly and has been paused. Check your microphone and try again in a moment."
                .to_string(),
        }))
    }

    pub(crate) fn record(&self, hint: Option<String>) {
        let mut s = self.state();
        s.failures.push_back(Instant::now());
        s.hint = hint;
    }

    pub(crate) fn clear(&self) {
        let mut s = self.state();
        s.failures.clear();
        s.shown = false;
        s.hint = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trips_after_three_and_clears() {
        let b = Breaker::default();
        assert!(matches!(b.check(), Gate::Open));
        b.record(None);
        b.record(None);
        assert!(matches!(b.check(), Gate::Open));
        b.record(None);
        assert!(matches!(b.check(), Gate::Paused(Some(m)) if m.starts_with("Voice input is failing repeatedly")));
        assert!(matches!(b.check(), Gate::Paused(None)));
        b.clear();
        assert!(matches!(b.check(), Gate::Open));
        for _ in 0..3 {
            b.record(Some("No microphone.".into()));
        }
        assert!(matches!(b.check(), Gate::Paused(Some(m)) if m == "No microphone. Voice input is paused for a moment."));
    }
}
