use std::time::Instant;

#[derive(Default)]
pub struct Clock {
    requested: Option<Instant>,
    armed: Option<Instant>,
    suspended: bool,
    has_frame_signal: bool,
}
impl Clock {
    pub fn request_tick_at(&mut self, at: Instant) {
        self.requested = Some(self.requested.map_or(at, |old| old.min(at)));
        if self.has_frame_signal && !self.suspended {
            self.arm();
        }
    }
    pub fn on_frame(&mut self) {
        self.has_frame_signal = true;
        if !self.suspended {
            self.arm();
        }
    }
    pub fn set_suspended(&mut self, suspended: bool) {
        self.suspended = suspended;
        if suspended {
            self.armed = None;
        } else {
            self.has_frame_signal = true;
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
        self.has_frame_signal = false;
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
        c.request_tick_at(start + Duration::from_millis(80));
        c.request_tick_at(start + Duration::from_millis(30));
        c.request_tick_at(start + Duration::from_millis(60));
        assert_eq!(c.deadline(), None);
        c.on_frame();
        assert_eq!(c.deadline(), Some(start + Duration::from_millis(30)));
        assert!(!c.take_due(start));
        assert!(c.take_due(start + Duration::from_millis(30)));
        c.request_tick_at(start + Duration::from_millis(40));
        assert_eq!(c.deadline(), None);
        c.on_frame();
        c.set_suspended(true);
        assert_eq!(c.deadline(), None);
        c.set_suspended(false);
        assert_eq!(c.deadline(), Some(start + Duration::from_millis(40)));
    }
}
