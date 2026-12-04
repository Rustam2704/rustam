//! Scroll inertia: the finger's speed while it moves, and the glide after it lifts. Pure arithmetic, no Wayland and
//! no clock of its own: the caller passes the time, so a skipped frame changes nothing.

use std::time::Instant;

/// How long a finger may stand still before its speed counts as zero, and how far back the speed looks (ms).
const WINDOW_MS: u32 = 100;
/// The most points the ring keeps (a touch screen reports far fewer in 100 ms).
const RING: usize = 32;
/// Speed limit at the lift (points per second).
const MAX_SPEED: f64 = 8000.0;
/// Slower than this at the lift: no glide.
const START_MIN: f64 = 50.0;
/// Slower than this while gliding: the glide is over.
const STOP_BELOW: f64 = 20.0;
/// Decay time of the speed (s): `v(t) = v0 * e^(-t / TAU)`.
const TAU: f64 = 0.325;
/// Faster than this (points per second) the glide is plainly moving: a touch that stops it was meant to stop it, not to
/// tap what lies under it. Slower is the glide's tail (about the last half second), where a tap is a tap.
const MOVING: f64 = 100.0;

/// Collects the speed from the finger's latest moves along one axis.
pub struct Tracker {
    points: [(u32, f64); RING],
    len: usize,
    head: usize,
}

impl Default for Tracker {
    fn default() -> Self {
        Self::new()
    }
}

impl Tracker {
    pub fn new() -> Self {
        Self { points: [(0, 0.0); RING], len: 0, head: 0 }
    }

    /// A move of the finger: compositor time (ms) and the position along the axis.
    pub fn push(&mut self, time_ms: u32, pos: f64) {
        self.points[self.head] = (time_ms, pos);
        self.head = (self.head + 1) % RING;
        self.len = (self.len + 1).min(RING);
    }

    /// Points per second at `now_ms`: the slope of the least-squares line through the points of the last 100 ms.
    /// Zero for fewer than two such points, or when the finger has stood still for 100 ms or more.
    pub fn velocity(&self, now_ms: u32) -> f64 {
        let mut pts: Vec<(f64, f64)> = Vec::with_capacity(self.len);
        for i in 0..self.len {
            let (t, p) = self.points[(self.head + RING - 1 - i) % RING];
            // a point stamped after `now_ms` (the clocks differ by a hair) counts as "now"
            let age = now_ms.wrapping_sub(t) as i32;
            if age >= WINDOW_MS as i32 {
                break;
            }
            pts.push((-f64::from(age.max(0)) / 1000.0, p));
        }
        if pts.len() < 2 {
            return 0.0;
        }
        let n = pts.len() as f64;
        let (mt, mp) = (
            pts.iter().map(|q| q.0).sum::<f64>() / n,
            pts.iter().map(|q| q.1).sum::<f64>() / n,
        );
        let (num, den) = pts.iter().fold((0.0, 0.0), |(a, b), q| {
            (a + (q.0 - mt) * (q.1 - mp), b + (q.0 - mt) * (q.0 - mt))
        });
        if den <= 0.0 {
            return 0.0;
        }
        (num / den).clamp(-MAX_SPEED, MAX_SPEED)
    }

    /// A new finger: forget the old points.
    #[cfg(test)]
    pub fn reset(&mut self) {
        self.len = 0;
        self.head = 0;
    }
}

/// The glide after the lift: the speed dies away exponentially.
#[derive(Clone, Copy, Debug)]
pub struct Fling {
    v0: f64,
    at: Instant,
}

impl Fling {
    /// `None` when the lift is slower than 50 points per second. The speed is limited to +-8000.
    pub fn start(velocity: f64, at: Instant) -> Option<Fling> {
        if !velocity.is_finite() || velocity.abs() < START_MIN {
            return None;
        }
        Some(Fling { v0: velocity.clamp(-MAX_SPEED, MAX_SPEED), at })
    }

    fn secs(&self, now: Instant) -> f64 {
        now.saturating_duration_since(self.at).as_secs_f64()
    }

    /// The distance covered by `now`, from the lift. Depends only on the time, not on earlier calls.
    pub fn offset(&self, now: Instant) -> f64 {
        self.v0 * TAU * (1.0 - (-self.secs(now) / TAU).exp())
    }

    /// The speed at `now` (points per second, the glide's own sign).
    pub fn speed(&self, now: Instant) -> f64 {
        self.v0 * (-self.secs(now) / TAU).exp()
    }

    /// The glide still moves plainly at `now` (faster than [`MOVING`]): a touch that comes down now stops it and clicks
    /// nothing; in the tail of the glide a touch is an ordinary tap.
    pub fn moving_at(&self, now: Instant) -> bool {
        !self.done(now) && self.speed(now).abs() > MOVING
    }

    /// The speed has fallen below 20 points per second.
    pub fn done(&self, now: Instant) -> bool {
        now >= self.done_at()
    }

    /// When the speed falls below 20 points per second: `TAU · ln(|v0| / 20)` after the lift.
    pub fn done_at(&self) -> Instant {
        self.after(TAU * (self.v0.abs() / STOP_BELOW).ln())
    }

    /// The inverse of `offset`: the first moment the glide has covered `distance` (points, the glide's own sign), or
    /// `None` when it stops short of it. `t = -TAU · ln(1 - distance / total)`.
    pub fn reach(&self, distance: f64) -> Option<Instant> {
        let share = distance / self.total();
        if !share.is_finite() || share >= 1.0 {
            return None;
        }
        Some(self.after(-TAU * (1.0 - share.max(0.0)).ln()))
    }

    /// The lift plus `secs`, at least a whole microsecond past the exact moment: at the returned time the glide is
    /// surely there, whatever the rounding of the floating point (it moves at least 20 points per second until done).
    fn after(&self, secs: f64) -> Instant {
        let micros = (secs.max(0.0) * 1e6).floor() as u64 + 2;
        self.at + std::time::Duration::from_micros(micros)
    }

    /// The whole distance until the stop.
    pub fn total(&self) -> f64 {
        self.v0 * TAU
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn fed(speed: f64, from_ms: u32, to_ms: u32, step: u32) -> Tracker {
        let mut t = Tracker::new();
        let mut ms = from_ms;
        while ms <= to_ms {
            t.push(ms, speed * f64::from(ms - from_ms) / 1000.0);
            ms += step;
        }
        t
    }

    #[test]
    fn steady_motion_gives_its_speed() {
        let t = fed(1000.0, 1000, 1200, 8);
        let v = t.velocity(1200);
        assert!((v - 1000.0).abs() <= 10.0, "{v}");
        let t = fed(-1000.0, 1000, 1200, 8);
        assert!((t.velocity(1200) + 1000.0).abs() <= 10.0);
    }

    #[test]
    fn a_stopped_finger_gives_zero() {
        let t = fed(1000.0, 1000, 1200, 8);
        assert_eq!(t.velocity(1200 + 120), 0.0);
        assert_eq!(t.velocity(1200 + 100 + 4), 0.0);
    }

    #[test]
    fn one_point_or_none_gives_zero() {
        let mut t = Tracker::new();
        assert_eq!(t.velocity(5), 0.0);
        t.push(0, 10.0);
        assert_eq!(t.velocity(10), 0.0);
        t.push(8, 20.0);
        assert!(t.velocity(10) > 0.0);
        t.reset();
        assert_eq!(t.velocity(10), 0.0);
    }

    #[test]
    fn old_points_do_not_count() {
        let mut t = Tracker::new();
        t.push(0, 0.0);
        t.push(10, 500.0);
        t.push(500, 600.0);
        assert_eq!(t.velocity(505), 0.0, "only one point is within 100 ms");
        t.push(510, 610.0);
        assert!((t.velocity(510) - 1000.0).abs() < 1.0);
    }

    #[test]
    fn the_start_speed_is_limited() {
        let t = fed(20000.0, 0, 90, 10);
        assert_eq!(t.velocity(90), 8000.0);
        let t = fed(-20000.0, 0, 90, 10);
        assert_eq!(t.velocity(90), -8000.0);
        let f = Fling::start(50000.0, Instant::now()).unwrap();
        assert!((f.total() - 8000.0 * TAU).abs() < 1e-9);
    }

    #[test]
    fn many_points_wrap_the_ring() {
        let t = fed(1000.0, 0, 5000, 1);
        assert!((t.velocity(5000) - 1000.0).abs() < 10.0);
    }

    #[test]
    fn offset_grows_and_reaches_total() {
        let t0 = Instant::now();
        let f = Fling::start(3000.0, t0).unwrap();
        let at = |ms| t0 + Duration::from_millis(ms);
        assert_eq!(f.offset(t0), 0.0);
        let mut prev = 0.0;
        for ms in (10..=5000).step_by(10) {
            let o = f.offset(at(ms));
            assert!(o >= prev, "not monotonic at {ms} ms");
            assert!(o <= f.total());
            prev = o;
        }
        assert!((f.total() - 3000.0 * 0.325).abs() < 1e-9);
        assert!((f.offset(at(10_000)) - f.total()).abs() < 1e-3);
        assert_eq!(f.offset(t0 - Duration::from_millis(5)), 0.0, "before the lift: still at zero");
    }

    #[test]
    fn done_comes_in_finite_time() {
        let t0 = Instant::now();
        let f = Fling::start(3000.0, t0).unwrap();
        let at = |ms| t0 + Duration::from_millis(ms);
        assert!(!f.done(t0));
        assert!(!f.done(at(1500)));
        assert!(f.done(at(1700)));
    }

    #[test]
    fn negative_speed_mirrors_positive() {
        let t0 = Instant::now();
        let (a, b) = (Fling::start(2500.0, t0).unwrap(), Fling::start(-2500.0, t0).unwrap());
        for ms in [0, 50, 300, 1000, 4000] {
            let now = t0 + Duration::from_millis(ms);
            assert_eq!(a.offset(now), -b.offset(now));
            assert_eq!(a.done(now), b.done(now));
        }
        assert_eq!(a.total(), -b.total());
    }

    #[test]
    fn a_slow_lift_starts_nothing() {
        let t0 = Instant::now();
        assert!(Fling::start(49.9, t0).is_none());
        assert!(Fling::start(-49.9, t0).is_none());
        assert!(Fling::start(0.0, t0).is_none());
        assert!(Fling::start(f64::NAN, t0).is_none());
        assert!(Fling::start(50.0, t0).is_some());
    }

    #[test]
    fn offset_does_not_depend_on_earlier_questions() {
        let t0 = Instant::now();
        let f = Fling::start(1800.0, t0).unwrap();
        let g = Fling::start(1800.0, t0).unwrap();
        let (a, b) = (t0 + Duration::from_millis(120), t0 + Duration::from_millis(900));
        let _ = (f.offset(a), f.done(a), f.offset(t0 + Duration::from_millis(400)));
        assert_eq!(f.offset(b), g.offset(b));
        assert_eq!(f.offset(a), g.offset(a));
    }

    /// A glide moves plainly while its speed is above `MOVING` and not in its tail: from 3000 points per second it does
    /// for `TAU · ln(30)` ≈ 1.1 s.
    #[test]
    fn a_glide_moves_plainly_until_its_tail() {
        let t0 = Instant::now();
        for v in [3000.0, -3000.0] {
            let f = Fling::start(v, t0).unwrap();
            assert!(f.moving_at(t0) && f.moving_at(t0 + Duration::from_millis(1000)));
            assert!(!f.moving_at(t0 + Duration::from_millis(1150)), "the tail");
            assert!(!f.moving_at(f.done_at()));
        }
        assert!(!Fling::start(90.0, t0).unwrap().moving_at(t0), "a slow glide is all tail");
    }

    /// A glide moves noticeably from its lift until its speed falls to `MOVING` (`TAU · ln(|v0| / MOVING)`), whichever its
    /// direction; after that, and for a glide that starts slower, it is the tail.
    #[test]
    fn a_glide_is_moving_until_its_speed_falls_to_the_threshold() {
        let t0 = Instant::now();
        for v in [2000.0, -2000.0] {
            let f = Fling::start(v, t0).unwrap();
            let turn = TAU * (2000.0_f64 / MOVING).ln();
            assert!(f.moving_at(t0) && f.moving_at(t0 + Duration::from_secs_f64(turn - 0.01)), "{v}");
            assert!(!f.moving_at(t0 + Duration::from_secs_f64(turn + 0.01)), "{v}: the tail");
            assert!(!f.moving_at(f.done_at()));
        }
        assert!(!Fling::start(MOVING * 0.9, t0).unwrap().moving_at(t0), "a slow glide is a tail from the start");
    }

    /// `reach` is the inverse of `offset`: at the moment it gives the glide has covered the distance, a hair before
    /// it has not; past the whole path there is no such moment. `done_at` is the moment `done` turns true.
    #[test]
    fn reach_inverts_the_offset_and_done_at_is_the_stop() {
        let t0 = Instant::now();
        for v in [1800.0, -1800.0, 60.0, -8000.0] {
            let f = Fling::start(v, t0).unwrap();
            for share in [0.0, 0.01, 0.3, 0.5, 0.9, 0.999] {
                let d = f.total() * share;
                let at = f.reach(d).expect("inside the path");
                assert!(f.offset(at).abs() >= d.abs(), "{v} {share}: covered at the moment");
                if share > 0.0 {
                    assert!(f.offset(at - Duration::from_micros(10)).abs() < d.abs(), "{v} {share}: not before it");
                }
            }
            assert_eq!(f.reach(f.total()), None, "the path ends before its total");
            assert_eq!(f.reach(f.total() * 1.5), None);
            assert!(f.done(f.done_at()) && !f.done(f.done_at() - Duration::from_micros(10)));
        }
    }
}
