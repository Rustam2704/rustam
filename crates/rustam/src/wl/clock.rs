use std::time::Instant;

/// The window's frame clock: the one owner of "a commit waits for the compositor's frame signal".
/// A tick asked for while no commit waits is armed by its time at once; while a commit waits, it is armed by the frame
/// signal of that commit (at most one frame per frame signal). A tick that changed nothing on screen makes no commit, so
/// the next tick it asks for goes by its time: the asker names the moment its next change is due, never "now" without a
/// change (that would be a busy loop).
#[derive(Default)]
pub struct Clock {
    requested: Option<Instant>,
    armed: Option<Instant>,
    suspended: bool,
    /// A commit was made and its frame signal has not come yet.
    awaiting_frame: bool,
}
impl Clock {
    pub fn request_tick_at(&mut self, at: Instant) {
        self.requested = Some(self.requested.map_or(at, |old| old.min(at)));
        if !self.awaiting_frame && !self.suspended {
            self.arm();
        }
    }
    /// The full set of ticks the content holds now (its earliest, or none): it replaces what was requested, so a tick
    /// no owner holds any more is neither armed nor taken. It is armed as `request_tick_at` arms.
    pub fn replace_request(&mut self, at: Option<Instant>) {
        self.requested = at;
        if !self.awaiting_frame && !self.suspended {
            self.armed = at;
        }
    }
    /// The window committed a frame and asked for its frame signal: ticks wait for that signal.
    pub fn on_commit(&mut self) {
        self.awaiting_frame = true;
        self.armed = None;
    }
    pub fn on_frame(&mut self) {
        self.awaiting_frame = false;
        if !self.suspended {
            self.arm();
        }
    }
    /// Whether a commit waits for its frame signal (the window commits again only after it).
    pub fn awaiting_frame(&self) -> bool {
        self.awaiting_frame
    }
    pub fn set_suspended(&mut self, suspended: bool) {
        self.suspended = suspended;
        if suspended {
            self.armed = None;
        } else {
            // A compositor may discard the outstanding callback while suspended.
            self.awaiting_frame = false;
            self.arm();
        }
    }
    fn arm(&mut self) {
        if let Some(at) = self.requested {
            self.armed = Some(at);
        }
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.armed
    }
    pub fn take_due(&mut self, now: Instant) -> bool {
        if self.suspended || !self.armed.is_some_and(|at| at <= now) {
            return false;
        }
        self.armed = None;
        self.requested = None;
        true
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn earliest_of_requests_and_frame_gate() {
        let start = Instant::now();
        let mut c = Clock::default();
        c.on_commit();
        c.request_tick_at(start + Duration::from_millis(80));
        c.request_tick_at(start + Duration::from_millis(30));
        c.request_tick_at(start + Duration::from_millis(60));
        assert_eq!(c.deadline(), None, "a commit waits: the frame signal arms");
        c.on_frame();
        assert_eq!(c.deadline(), Some(start + Duration::from_millis(30)));
        assert!(!c.take_due(start));
        assert!(c.take_due(start + Duration::from_millis(30)));
        c.on_commit();
        c.request_tick_at(start + Duration::from_millis(40));
        assert_eq!(c.deadline(), None);
        c.on_frame();
        c.set_suspended(true);
        assert_eq!(c.deadline(), None);
        c.set_suspended(false);
        assert_eq!(c.deadline(), Some(start + Duration::from_millis(40)));
    }
    /// A tick that changed nothing makes no commit and so gets no frame signal: the tick it asks for next is armed by
    /// its time (before, it waited for a frame signal that never came and a glide stopped half way).
    #[test]
    fn a_tick_without_a_commit_arms_the_next_by_its_time() {
        let start = Instant::now();
        let mut c = Clock::default();
        c.request_tick_at(start);
        assert!(c.take_due(start));
        c.request_tick_at(start + Duration::from_millis(25));
        assert_eq!(c.deadline(), Some(start + Duration::from_millis(25)), "no commit waits: armed by time");
        assert!(!c.awaiting_frame());
        c.on_commit();
        assert_eq!(c.deadline(), None, "a commit made in the same pass takes the arming back");
        assert!(c.awaiting_frame());
        c.on_frame();
        assert_eq!(c.deadline(), Some(start + Duration::from_millis(25)));
        assert!(!c.awaiting_frame());
        // a suspended window commits nothing and ticks never
        c.on_commit();
        c.set_suspended(true);
        c.request_tick_at(start);
        assert_eq!(c.deadline(), None);
        c.set_suspended(false);
        assert!(!c.awaiting_frame(), "the callback discarded while suspended does not hold the clock");
        assert_eq!(c.deadline(), Some(start));
    }
}
