//! The glow behind the status icon: translation of the old hub's `ui/glow.rs` (cairo -> tiny-skia).
//!
//! The seam is three questions, asked by the clock owner (`Tray`), which also owns the icon drawn over the glow:
//! * `interval` — how often the picture may change (`None`: it never does, one picture is drawn and no clock runs);
//! * `frame` — which picture is shown `t` after the state began, as a number: the clock ticks at `interval`, but a
//!   picture is drawn and sent to the panel only when this number changes;
//! * `paint` — draw that picture's glow into a square.
use std::time::Duration;

use tiny_skia::{Color, GradientStop, Paint, Pixmap, Point, RadialGradient, Rect, SpreadMode, Transform};

/// How a glow moves in time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Motion {
    /// The same brightness (0..=1) all the time.
    Steady(f64),
    /// Rises smoothly from `low` to full over `rise`, sinks back over `fall`, again and again; a state begins at
    /// `low`, so a state that has just come up is seen growing.
    Swell { low: f64, rise: Duration, fall: Duration },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glow {
    /// red, green, blue, 0..=1
    pub colour: (f64, f64, f64),
    pub motion: Motion,
}

/// Time between the ticks of a moving glow.
pub const TICK: Duration = Duration::from_millis(100);
/// Brightness steps of the swell: two moments on the same step are the same picture.
pub const STEPS: u32 = 32;

impl Glow {
    pub fn interval(&self) -> Option<Duration> {
        matches!(self.motion, Motion::Swell { .. }).then_some(TICK)
    }

    /// The picture shown `t` after the state began.
    pub fn frame(&self, t: Duration) -> u32 {
        (self.level(t) * f64::from(STEPS)).round() as u32
    }

    /// Brightness 0..=1 at `t` after the state began.
    fn level(&self, t: Duration) -> f64 {
        match self.motion {
            Motion::Steady(level) => level,
            Motion::Swell { low, rise, fall } => {
                let (rise, fall) = (rise.as_secs_f64(), fall.as_secs_f64());
                let at = t.as_secs_f64() % (rise + fall);
                let up = if at < rise { smooth(at / rise) } else { smooth(1.0 - (at - rise) / fall) };
                low + (1.0 - low) * up
            }
        }
    }

    /// Paint the glow of picture `frame` into the square `pixmap` (the icon is drawn over it by the caller). A soft
    /// light from the centre that fades out towards the edge; a brighter picture is both stronger and wider.
    pub fn paint(&self, pixmap: &mut Pixmap, frame: u32) {
        let size = pixmap.width() as f32;
        let level = (f64::from(frame) / f64::from(STEPS)).clamp(0.0, 1.0);
        let (r, g, b) = self.colour;
        let centre = size / 2.0;
        let reach = size / 2.0 * (0.72 + 0.28 * level as f32);
        let stop = |at: f32, alpha: f64| {
            Color::from_rgba(r as f32, g as f32, b as f32, alpha as f32).map(|c| GradientStop::new(at, c))
        };
        let stops = [stop(0.0, 0.95 * level), stop(0.55, 0.70 * level), stop(1.0, 0.0)];
        let Some(stops) = stops.into_iter().collect::<Option<Vec<_>>>() else { return };
        let middle = Point::from_xy(centre, centre);
        let Some(shader) =
            RadialGradient::new(middle, 0.0, middle, reach, stops, SpreadMode::Pad, Transform::identity())
        else {
            return;
        };
        let Some(square) = Rect::from_xywh(0.0, 0.0, size, pixmap.height() as f32) else { return };
        let paint = Paint { shader, anti_alias: false, ..Paint::default() };
        pixmap.fill_rect(square, &paint, Transform::identity(), None);
    }
}

/// The first moment after `elapsed` (counted from the state's start, in whole ticks of `glow.interval()`) at which
/// the picture differs from `shown`; how long from `elapsed` to it. `None`: it never will (a steady glow), so no
/// timer is needed at all.
pub fn until_change(glow: &Glow, elapsed: Duration, shown: u32) -> Option<Duration> {
    let every = glow.interval()?;
    let first = (elapsed.as_nanos() / every.as_nanos()) as u32 + 1;
    // a swell repeats; far more ticks than one period cover every frame it has
    (first..first + 1000).map(|k| every * k).find(|at| glow.frame(*at) != shown).map(|at| at - elapsed)
}

/// 0 -> 0, 1 -> 1, no jerk at either end.
fn smooth(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

#[cfg(test)]
mod tests {
    use super::*;
    const SWELL: Glow = Glow {
        colour: (1.0, 0.8, 0.2),
        motion: Motion::Swell { low: 0.25, rise: Duration::from_millis(1800), fall: Duration::from_millis(900) },
    };

    #[test]
    fn swell_begins_low_rises_to_full_and_comes_back() {
        let at = |ms: u64| SWELL.level(Duration::from_millis(ms));
        assert_eq!(at(0), 0.25);
        assert!((at(1800) - 1.0).abs() < 1e-9, "full at the end of the rise");
        assert!((at(2700) - 0.25).abs() < 1e-9, "one period later it is low again");
        // never falls during the rise, never rises during the fall, never leaves low..=1
        let levels: Vec<f64> = (0..=2700).step_by(50).map(at).collect();
        assert!(levels[..=36].windows(2).all(|w| w[1] >= w[0]));
        assert!(levels[36..54].windows(2).all(|w| w[1] <= w[0]));
        assert!(levels.iter().all(|l| (0.25..=1.0).contains(l)));
    }

    #[test]
    fn only_a_moving_glow_has_a_clock_and_frames() {
        let steady = Glow { colour: (0.0, 1.0, 0.0), motion: Motion::Steady(0.75) };
        assert_eq!(steady.interval(), None);
        assert_eq!(steady.frame(Duration::ZERO), steady.frame(Duration::from_secs(100)));
        assert_eq!(SWELL.interval(), Some(TICK));
        // the smooth ends hold a picture for several ticks: fewer pictures are sent than ticks pass
        let frames: Vec<u32> = (0..27).map(|tick| SWELL.frame(TICK * tick)).collect();
        let mut distinct = frames.clone();
        distinct.dedup();
        assert!(distinct.len() < frames.len() && frames.iter().all(|f| (8..=STEPS).contains(f)), "{frames:?}");
    }

    #[test]
    fn frame_numbers_follow_the_formulas() {
        let ms = Duration::from_millis;
        // swell: round(level * 32); low 0.25 -> 8, the middle of the rise is 0.25 + 0.75 * 0.5 -> 20, full -> 32
        assert_eq!(SWELL.frame(ms(0)), 8);
        assert_eq!(SWELL.frame(ms(900)), 20);
        assert_eq!(SWELL.frame(ms(1800)), 32);
        assert_eq!(SWELL.frame(ms(2700)), 8);
        // steady: round(0.75 * 32) = 24, round(0.8 * 32) = 26
        assert_eq!(Glow { colour: (0.0, 1.0, 0.0), motion: Motion::Steady(0.75) }.frame(ms(5)), 24);
        assert_eq!(Glow { colour: (0.0, 1.0, 0.0), motion: Motion::Steady(0.8) }.frame(ms(5)), 26);
    }

    #[test]
    fn the_next_change_is_a_tick_where_the_frame_differs() {
        let ms = Duration::from_millis;
        let steady = Glow { colour: (0.0, 1.0, 0.0), motion: Motion::Steady(0.8) };
        assert_eq!(until_change(&steady, ms(0), 26), None);
        // a state that has just begun sits at frame 8; the first tick with another number comes within a few ticks
        let wait = until_change(&SWELL, ms(0), SWELL.frame(ms(0))).unwrap();
        assert_eq!(wait.as_millis() % 100, 0);
        assert!(wait >= TICK && SWELL.frame(wait) != 8 && SWELL.frame(wait - TICK) == 8);
        // from the middle of a tick the wait ends on the tick grid of the state
        let wait = until_change(&SWELL, ms(1234), SWELL.frame(ms(1234))).unwrap();
        assert_eq!((ms(1234) + wait).as_millis() % 100, 0);
        assert!(wait <= ms(100 + 1234 % 100) || SWELL.frame(ms(1234) + wait) != SWELL.frame(ms(1234)));
    }

    #[test]
    fn paint_leaves_corners_clear_and_brightens_the_centre_with_the_frame() {
        let draw = |frame| {
            let mut pixmap = Pixmap::new(48, 48).unwrap();
            SWELL.paint(&mut pixmap, frame);
            pixmap
        };
        let (dim, bright) = (draw(8), draw(32));
        for pixmap in [&dim, &bright] {
            for (x, y) in [(0, 0), (47, 0), (0, 47), (47, 47)] {
                assert_eq!(pixmap.pixel(x, y).unwrap().alpha(), 0, "corner {x},{y}");
            }
        }
        let centre = |pixmap: &Pixmap| pixmap.pixel(24, 24).unwrap().alpha();
        assert!(centre(&dim) > 0 && centre(&bright) > centre(&dim), "{} {}", centre(&dim), centre(&bright));
        // frame 0 is no light at all
        assert!(draw(0).pixels().iter().all(|p| p.alpha() == 0));
    }
}
