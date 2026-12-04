//! The scroll nodes' bars, as the old hub's: GTK4's overlay indicator (`gtkscrolledwindow.c`) in libadwaita 1.10's style
//! (its `scrollbar` rules, dark variant). A thin slider shows when the node scrolls or the pointer moves over it, swells
//! into a wide slider on a trough when the pointer comes near the edge, and fades out 2 s after the last scroll.
//!
//! - Fade: the bar's opacity goes to 1 on a scroll (`indicator_value_changed`) or a move over the node
//!   (`gtk_scrolled_window_motion`), to 0 once `INDICATOR_FADE_OUT_DELAY` = 2000 ms passed since the last scroll and the
//!   pointer is not over the bar (`maybe_hide_indicator`); each fade runs `INDICATOR_FADE_OUT_DURATION` = 1000 ms on an
//!   ease-out cubic from where it stands (`indicator_start_fade`, `indicator_fade_cb`). GTK checks the hide every
//!   500 ms; here it is one exact time (`Bars::due`).
//! - Over: the pointer within 5 px of the bar's widget (10 px once over) across the axis (`coords_close_to_indicator`),
//!   or the thumb held. Over, the bar is `.hovering`: libadwaita's `transition: all 200ms linear` takes the slider from
//!   3 px at 4 px from the edge to 8 px at 8 px from it, and lays a trough of `currentColor` 10 % under it.
//! - Colours (`currentColor` is the dark window's white): the slider 20 %, 40 % under the pointer, 60 % held; a 1 px
//!   outline of `--scrollbar-outline-color` (rgb(0 0 12 / 95 %)) at 35 %, 60 % over. Ends 9 px from the node's edges, the
//!   slider at least 160 px long (four times GTK's 40, the owner's word 26.11), fully rounded.
//!
//! The transitions are times, not stored frames: a look is a function of the time (`Ramp::value`), and the window takes
//! frames only while one runs (`Bars::tick_due`). An idle window gets none.
use crate::*;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// `INDICATOR_FADE_OUT_DURATION`: a fade in or out.
pub const FADE: Duration = Duration::from_millis(1000);
/// `INDICATOR_FADE_OUT_DELAY`: from the last scroll to the fade out.
pub const HIDE_AFTER: Duration = Duration::from_millis(2000);
/// libadwaita's `transition: all 200ms linear` between the thin and the wide bar.
pub const SWELL: Duration = Duration::from_millis(200);
/// The step between the frames a running transition asks for.
pub const FRAME: Duration = Duration::from_millis(16);

/// Logical px: across the axis, from the node's edge.
const THIN_MARGIN: f32 = 4.0;
const THIN_WIDTH: f32 = 3.0;
const WIDE_MARGIN: f32 = 8.0;
const WIDE_WIDTH: f32 = 8.0;
/// Along the axis: the trough's margin at both ends, the shortest slider.
pub(crate) const END_MARGIN: f32 = 9.0;
/// Four times GTK's 40 px (the owner's word 26.11: easy to take with the pointer). The thumb's travel (the lane less the
/// thumb) stands for the whole scroll (`TreeState::offset_at_thumb`), so a long content goes further for a pixel of it.
pub(crate) const MIN_LEN: f32 = 160.0;
/// `INDICATOR_CLOSE_DISTANCE`, `INDICATOR_FAR_DISTANCE`.
const NEAR: f32 = 5.0;
const FAR: f32 = 10.0;

/// The bar's widget across the axis (its margins and its slider): what takes the pointer.
pub(crate) fn widget_width(over: bool) -> f32 {
    if over { WIDE_MARGIN * 2.0 + WIDE_WIDTH } else { THIN_MARGIN * 2.0 + THIN_WIDTH }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ease {
    OutCubic,
    Linear,
}

/// A value going from `from` to `to` over `len` from `start`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Ramp {
    from: f32,
    to: f32,
    start: Instant,
    len: Duration,
    ease: Ease,
}
impl Ramp {
    fn still(value: f32, at: Instant) -> Self {
        Self { from: value, to: value, start: at, len: Duration::ZERO, ease: Ease::Linear }
    }
    fn value(&self, now: Instant) -> f32 {
        let gone = now.saturating_duration_since(self.start);
        if gone >= self.len {
            return self.to;
        }
        let t = gone.as_secs_f32() / self.len.as_secs_f32();
        let eased = match self.ease {
            // `gtk_progress_tracker_get_ease_out_cubic`
            Ease::OutCubic => {
                let p = t - 1.0;
                p * p * p + 1.0
            }
            Ease::Linear => t,
        };
        self.from + (self.to - self.from) * eased
    }
    fn running(&self, now: Instant) -> bool {
        self.from != self.to && now < self.start + self.len
    }
    /// Towards `to` from where it stands at `at`; already going there, it goes on.
    fn toward(self, to: f32, at: Instant, len: Duration, ease: Ease) -> Self {
        if self.to == to { self } else { Self { from: self.value(at), to, start: at, len, ease } }
    }
}

#[derive(Clone, Copy, Debug)]
struct Bar {
    fade: Ramp,
    swell: Ramp,
    over: bool,
    /// The last scroll (or the move that showed it): the fade out comes `HIDE_AFTER` after it.
    last: Instant,
    offset: Offset,
}
impl Bar {
    /// When the shown bar starts to fade out; none while it is hidden or going, the pointer over it, or its thumb held.
    fn hide_at(&self, held: bool) -> Option<Instant> {
        (self.fade.to > 0.0 && !self.over && !held).then_some(self.last + HIDE_AFTER)
    }
}

/// What a bar draws now (device px; the radius logical, as the painter takes it).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarPaint {
    pub trough: RectPx,
    pub trough_color: Color,
    pub slider: RectPx,
    pub slider_color: Color,
    pub outline: Color,
    /// Logical px: half the slider's width (libadwaita's 99 px corners on it).
    pub radius: f32,
    pub opacity: f32,
}
impl BarPaint {
    /// Every pixel it may touch: the trough and the slider with its outline.
    pub fn area(&self) -> RectPx {
        let outline = RectPx { x: self.slider.x - 1, y: self.slider.y - 1, w: self.slider.w + 2, h: self.slider.h + 2 };
        let (a, b) = (self.trough, outline);
        let (x, y) = (a.x.min(b.x), a.y.min(b.y));
        RectPx { x, y, w: a.right().max(b.right()) - x, h: a.bottom().max(b.bottom()) - y }
    }
}

/// The bars of a window's scroll nodes: one per node that has one, kept while the layout has it.
#[derive(Clone, Debug, Default)]
pub struct Bars {
    bars: BTreeMap<Key, Bar>,
    painted: BTreeMap<Key, BarPaint>,
    tick: Option<Instant>,
}

fn white(alpha: f32) -> Color {
    rustam_style::Role::ScrollSlider.color().with_alpha((alpha * 255.0).round().clamp(0.0, 255.0) as u8)
}
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

impl Bars {
    pub(crate) fn is_over(&self, key: Key) -> bool {
        self.bars.get(&key).is_some_and(|b| b.over)
    }
    /// The one exact time the bars hold: the earliest fade out to start.
    pub fn due(&self, held: Option<Key>) -> Option<Instant> {
        self.bars.iter().filter_map(|(k, b)| b.hide_at(held == Some(*k))).min()
    }
    /// The next frame a running transition asks for (none when nothing runs).
    pub fn tick_due(&self) -> Option<Instant> {
        self.tick
    }
    /// The opacity and the swell of the bar of `key` now (0, 0 for a node without one).
    pub fn look(&self, key: Key, now: Instant) -> (f32, f32) {
        self.bars.get(&key).map_or((0.0, 0.0), |b| (b.fade.value(now), b.swell.value(now)))
    }
}

impl TreeState {
    /// The pointer moved to `point` (`None`: it left the window) at `now`: over a scroll node its bar shows, near the
    /// bar's edge it swells. `true`: a bar's "over" changed, so its widget (what takes the pointer) changed width and the
    /// window lays the tree out again.
    pub fn bars_pointer(&mut self, laid: &Laid, point: Option<Point>, scale120: u32, now: Instant) -> bool {
        let held = self.held_bar();
        let s = scale120 as f32 / 120.0;
        let mut changed = false;
        for (key, bar) in &mut self.bars.bars {
            let Some(item) = laid.get(*key) else { continue };
            let vertical = !matches!(item.scroll_spec.map(|s| s.axis), Some(ScrollAxis::Horizontal));
            let area = item.inner.intersect(item.clip);
            let inside = point.is_some_and(|p| p.x >= area.x && p.y >= area.y && p.x < area.right() && p.y < area.bottom());
            if inside && bar.fade.to < 1.0 {
                // `indicator_start_fade (1.0)` on a move: the time of the fade out is reset only when it shows anew.
                bar.last = now;
                bar.fade = bar.fade.toward(1.0, now, FADE, Ease::OutCubic);
            }
            let reach = (widget_width(bar.over) + if bar.over { FAR } else { NEAR }) * s;
            let close = inside
                && point.is_some_and(|p| {
                    if vertical { (item.inner.right() - p.x) as f32 <= reach } else { (item.inner.bottom() - p.y) as f32 <= reach }
                });
            let over = close || held == Some(*key);
            if over != bar.over {
                bar.over = over;
                bar.swell = bar.swell.toward(if over { 1.0 } else { 0.0 }, now, SWELL, Ease::Linear);
                if !over {
                    // `maybe_hide_indicator` waits for the pointer to leave; it hides at its next check once the delay passed.
                    bar.last = bar.last.max(now.checked_sub(HIDE_AFTER).unwrap_or(now));
                }
                changed = true;
            }
        }
        changed
    }
}

/// Take the bars to `now` on the laid tree: a scroll node whose offset moved shows its bar, a bar whose time came fades
/// out, and what each draws now goes into `laid.bars`. Returns the rectangles (device px) whose pixels changed. Called
/// after every layout and on every frame tick and timer of the window.
pub fn bars_frame(state: &mut TreeState, laid: &mut Laid, scale120: u32, now: Instant) -> Vec<RectPx> {
    let held = state.held_bar();
    let hover = state.hover;
    let s = scale120 as f32 / 120.0;
    let mut seen = Vec::new();
    for item in &laid.items {
        let (Some(spec), Some(content), Some(viewport)) = (item.scroll_spec, item.content_size, item.scroll_viewport) else {
            continue;
        };
        if item.kind_tag != KindTag::Scroll || !laid.index.contains_key(&item.key.service(2)) {
            continue;
        }
        let offset = clamp_scroll(state.scroll.get(&item.key).copied().unwrap_or_default(), content, viewport, spec.axis);
        let bar = state.bars.bars.entry(item.key).or_insert(Bar {
            fade: Ramp::still(0.0, now),
            swell: Ramp::still(0.0, now),
            over: false,
            last: now,
            offset,
        });
        if bar.offset != offset {
            // `indicator_value_changed`
            bar.offset = offset;
            bar.last = now;
            bar.fade = bar.fade.toward(1.0, now, FADE, Ease::OutCubic);
        }
        seen.push(item.key);
    }
    let bars = &mut state.bars;
    bars.bars.retain(|k, _| seen.contains(k));
    let mut damage = Vec::new();
    bars.painted.retain(|k, p| {
        let keep = seen.contains(k);
        if !keep {
            damage.push(p.area());
        }
        keep
    });
    let mut running = false;
    for (&key, bar) in &mut bars.bars {
        if let Some(at) = bar.hide_at(held == Some(key)).filter(|&at| at <= now) {
            bar.fade = Ramp { from: bar.fade.value(at), to: 0.0, start: at, len: FADE, ease: Ease::OutCubic };
        }
        running |= bar.fade.running(now) || bar.swell.running(now);
        let paint = paint_of(laid, key, bar, s, now, hover == Some(key.service(2)), held == Some(key));
        let old = bars.painted.get(&key).copied();
        if old != paint {
            damage.extend(old.map(|p| p.area()));
            damage.extend(paint.map(|p| p.area()));
            match paint {
                Some(p) => bars.painted.insert(key, p),
                None => bars.painted.remove(&key),
            };
        }
    }
    bars.tick = running.then_some(now + FRAME);
    laid.bars = bars.painted.clone();
    damage
}

fn paint_of(laid: &Laid, key: Key, bar: &Bar, s: f32, now: Instant, hot: bool, held: bool) -> Option<BarPaint> {
    let opacity = bar.fade.value(now);
    if opacity <= 0.0 {
        return None;
    }
    let item = laid.get(key)?;
    let track = laid.get(key.service(1))?.rect;
    let thumb = laid.get(key.service(2))?.rect;
    let vertical = !matches!(item.scroll_spec.map(|s| s.axis), Some(ScrollAxis::Horizontal));
    let e = bar.swell.value(now);
    let margin = (lerp(THIN_MARGIN, WIDE_MARGIN, e) * s).round() as i32;
    let width = ((lerp(THIN_WIDTH, WIDE_WIDTH, e) * s).round() as i32).max(1);
    let (trough, slider) = if vertical {
        let x = item.inner.right() - margin - width;
        (RectPx { x, y: track.y, w: width, h: track.h }, RectPx { x, y: thumb.y, w: width, h: thumb.h })
    } else {
        let y = item.inner.bottom() - margin - width;
        (RectPx { x: track.x, y, w: track.w, h: width }, RectPx { x: thumb.x, y, w: thumb.w, h: width })
    };
    let slider_alpha = if held { 0.6 } else if hot { 0.4 } else { 0.2 };
    Some(BarPaint {
        trough,
        trough_color: white(0.10 * e),
        slider,
        slider_color: white(slider_alpha),
        outline: rustam_style::Role::ScrollOutline.color().with_alpha((0.95 * lerp(0.35, 0.60, e) * 255.0).round() as u8),
        radius: width as f32 / s / 2.0,
        opacity,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(rows: usize) -> Node {
        tree_of(rows, 100.0)
    }
    /// `rows` rows of 20 px in a scroll `height` px high.
    fn tree_of(rows: usize, height: f32) -> Node {
        let mut list = Node::new(Key::from_text("list"), Kind::Col);
        for i in 0..rows {
            let mut row = Node::new(Key::from_number(i as u64), Kind::Row);
            row.size.h = AxisRule { rule: SizeRule::Fixed(20.0), min: None, max: None };
            list.children.push(row);
        }
        let mut scroll = Node::new(Key::from_text("scroll"), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
        scroll.size.w = AxisRule { rule: SizeRule::Fixed(200.0), min: None, max: None };
        scroll.size.h = AxisRule { rule: SizeRule::Fixed(height), min: None, max: None };
        scroll.children.push(list);
        let mut root = Node::new(Key::from_text("root"), Kind::Col);
        root.children.push(scroll);
        root
    }
    struct NoText;
    impl Measure for NoText {
        fn text(&self, _: &TextSpec, _: Option<i32>, _: u32) -> SizePx {
            SizePx::default()
        }
        fn image(&self, _: &ImageSpec, _: u32) -> SizePx {
            SizePx::default()
        }
    }
    fn scroll_key() -> Key {
        Key::from_text("scroll")
    }
    fn lay(root: &Node, state: &TreeState) -> Laid {
        layout_with_state(root, SizePx { w: 400, h: 400 }, 120, &NoText, state)
    }

    #[test]
    fn a_scroll_shows_the_thin_bar_and_it_fades_out_at_one_time_after_which_no_frame_is_asked() {
        let root = tree(20);
        let mut state = TreeState::default();
        let t0 = Instant::now();
        let mut laid = lay(&root, &state);
        // first sight: hidden, nothing to draw, no time, no frame
        assert!(bars_frame(&mut state, &mut laid, 120, t0).is_empty());
        assert!(laid.bars.is_empty());
        assert_eq!((state.bars.due(None), state.bars.tick_due()), (None, None));
        // a wheel scroll: the bar shows thin at the edge (3 px, 4 px in), frames run while it fades in
        let out = state.wheel(&laid, Point { x: 50, y: 50 }, 0, 40);
        assert!(out.changed);
        let mut laid = lay(&root, &state);
        let damage = bars_frame(&mut state, &mut laid, 120, t0);
        assert!(damage.is_empty(), "at the very start of the fade nothing shows yet");
        let t = t0 + Duration::from_millis(100);
        let damage = bars_frame(&mut state, &mut laid, 120, t);
        let paint = laid.bars[&scroll_key()];
        assert_eq!(damage, vec![paint.area()]);
        assert_eq!((paint.slider.x, paint.slider.w), (200 - 4 - 3, 3));
        assert!(paint.opacity > 0.25 && paint.opacity < 0.3, "ease-out cubic: {}", paint.opacity);
        assert_eq!(paint.slider_color, white(0.2));
        assert_eq!(paint.trough_color.a, 0, "no trough while thin");
        assert_eq!(state.bars.tick_due(), Some(t + FRAME));
        // the fade in ends: no frames; the one time is the fade out, 2 s after the scroll
        let t = t0 + FADE;
        bars_frame(&mut state, &mut laid, 120, t);
        assert_eq!(laid.bars[&scroll_key()].opacity, 1.0);
        assert_eq!(state.bars.tick_due(), None);
        assert_eq!(state.bars.due(None), Some(t0 + HIDE_AFTER));
        // its time: it fades out over a second from then, and after that nothing is drawn, asked or timed
        bars_frame(&mut state, &mut laid, 120, t0 + HIDE_AFTER);
        assert_eq!(state.bars.due(None), None);
        assert!(state.bars.tick_due().is_some());
        let damage = bars_frame(&mut state, &mut laid, 120, t0 + HIDE_AFTER + FADE);
        assert!(!damage.is_empty() && laid.bars.is_empty());
        assert_eq!((state.bars.due(None), state.bars.tick_due()), (None, None));
        assert!(bars_frame(&mut state, &mut laid, 120, t0 + HIDE_AFTER * 10).is_empty(), "idle: nothing changes");
    }

    #[test]
    fn the_pointer_near_the_edge_swells_the_bar_and_widens_what_takes_it() {
        let root = tree(20);
        let mut state = TreeState::default();
        let t0 = Instant::now();
        let mut laid = lay(&root, &state);
        bars_frame(&mut state, &mut laid, 120, t0);
        let thin = laid.get(scroll_key().service(2)).unwrap().rect;
        assert_eq!((thin.x, thin.w), (200 - 11, 11), "the thin widget: 4 + 3 + 4");
        assert_eq!((thin.y, thin.h), (9, 82), "9 px from the end; the trough of 82 is shorter than the shortest thumb, 160 px");
        // a move far from the edge shows it, thin
        assert!(!state.bars_pointer(&laid, Some(Point { x: 50, y: 50 }), 120, t0));
        // 16 px from the edge (the widget's 11 + 5): over
        assert!(state.bars_pointer(&laid, Some(Point { x: 200 - 16, y: 50 }), 120, t0));
        let mut laid = lay(&root, &state);
        let wide = laid.get(scroll_key().service(2)).unwrap().rect;
        assert_eq!((wide.x, wide.w), (200 - 24, 24), "the wide widget: 8 + 8 + 8");
        bars_frame(&mut state, &mut laid, 120, t0 + SWELL + FADE);
        let paint = laid.bars[&scroll_key()];
        assert_eq!((paint.slider.x, paint.slider.w), (200 - 8 - 8, 8));
        assert_eq!(paint.trough_color, white(0.1));
        assert_eq!((paint.trough.y, paint.trough.h), (9, 100 - 18));
        // over, it never fades
        assert_eq!(state.bars.due(None), None);
        // 34 px away (24 + 10) it stays over; 35 it leaves, and the fade out is due at once (the delay has passed)
        assert!(!state.bars_pointer(&laid, Some(Point { x: 200 - 34, y: 50 }), 120, t0 + HIDE_AFTER * 2));
        assert!(state.bars_pointer(&laid, Some(Point { x: 200 - 36, y: 50 }), 120, t0 + HIDE_AFTER * 2));
        assert_eq!(state.bars.due(None), Some(t0 + HIDE_AFTER * 2));
    }

    #[test]
    fn dragging_the_thumb_scrolls_and_keeps_the_bar_wide() {
        // 100 rows (2000 px) in a view of 300: the lane is 300 − 2 × 9 = 282 px, the thumb its shortest, 160 px (four times
        // GTK's 40, the owner's word 26.11), so the travel is 122 px for the scroll's range of 1700 px
        let root = tree_of(100, 300.0);
        let mut state = TreeState::default();
        let t0 = Instant::now();
        let mut laid = lay(&root, &state);
        bars_frame(&mut state, &mut laid, 120, t0);
        state.bars_pointer(&laid, Some(Point { x: 195, y: 20 }), 120, t0);
        let laid = lay(&root, &state);
        let (track, thumb) = (laid.get(scroll_key().service(1)).unwrap().rect, laid.get(scroll_key().service(2)).unwrap().rect);
        assert_eq!((track.h, thumb.h), (282, 160));
        state.button(&laid, true, Point { x: 195, y: thumb.y + 5 }, Button::Primary, Duration::ZERO);
        assert_eq!(state.held_bar(), Some(scroll_key()));
        // half the travel is half the range: a long content goes further for a pixel of the pointer
        let out = state.pointer_move(&laid, Point { x: 100, y: thumb.y + 5 + 61 });
        assert!(out.changed);
        assert_eq!(state.scroll[&scroll_key()].y, 850);
        // the end of the travel is the end of the content, and the thumb stands at the end of the lane under the pointer
        state.pointer_move(&laid, Point { x: 100, y: thumb.y + 5 + 122 });
        assert_eq!(state.scroll[&scroll_key()].y, 1700);
        let moved = lay(&root, &state).get(scroll_key().service(2)).unwrap().rect;
        assert_eq!((moved.y, moved.bottom()), (thumb.y + 122, track.bottom()));
        // the pointer far from the bar: held, it stays wide
        assert!(!state.bars_pointer(&laid, Some(Point { x: 100, y: 60 }), 120, t0));
        assert!(state.bars.is_over(scroll_key()));
    }
    /// A lane shorter than the shortest thumb: the thumb is the whole lane, and its drag moves nothing (no travel, never a
    /// negative one).
    /// The bar is the pointer's: a press made by a finger takes neither the thumb nor the track (no page of scroll), the
    /// pointer's press on the same places does.
    #[test]
    fn a_fingers_press_on_the_track_or_the_thumb_takes_nothing() {
        let root = tree_of(100, 300.0);
        let t0 = Instant::now();
        let wide = |state: &mut TreeState| {
            let mut laid = lay(&root, state);
            bars_frame(state, &mut laid, 120, t0);
            state.bars_pointer(&laid, Some(Point { x: 195, y: 20 }), 120, t0);
            lay(&root, state)
        };
        let mut state = TreeState::default();
        let laid = wide(&mut state);
        let thumb = laid.get(scroll_key().service(2)).unwrap().rect;
        let track = Point { x: 195, y: thumb.bottom() + 5 };
        state.button_by(&laid, true, track, Button::Primary, Duration::ZERO, true);
        state.button_by(&laid, false, track, Button::Primary, Duration::ZERO, true);
        assert!(state.scroll.get(&scroll_key()).is_none_or(|o| o.y == 0), "no page of scroll for a finger");
        state.button_by(&laid, true, Point { x: 195, y: thumb.y + 5 }, Button::Primary, Duration::ZERO, true);
        assert_eq!(state.held_bar(), None, "no thumb in a finger's hand");
        state.button_by(&laid, false, Point { x: 195, y: thumb.y + 5 }, Button::Primary, Duration::ZERO, true);
        // the pointer's press there scrolls a page
        let mut state = TreeState::default();
        let laid = wide(&mut state);
        state.button(&laid, true, track, Button::Primary, Duration::ZERO);
        assert_eq!(state.scroll[&scroll_key()].y, 300, "a page for the pointer");
    }

    #[test]
    fn a_lane_shorter_than_the_shortest_thumb_is_all_thumb() {
        let root = tree(20);
        let mut state = TreeState::default();
        let t0 = Instant::now();
        let mut laid = lay(&root, &state);
        bars_frame(&mut state, &mut laid, 120, t0);
        state.bars_pointer(&laid, Some(Point { x: 195, y: 20 }), 120, t0);
        let laid = lay(&root, &state);
        let (track, thumb) = (laid.get(scroll_key().service(1)).unwrap().rect, laid.get(scroll_key().service(2)).unwrap().rect);
        assert_eq!((thumb.y, thumb.h), (track.y, track.h));
        assert_eq!(track.h, 82);
        state.button(&laid, true, Point { x: 195, y: thumb.y + 5 }, Button::Primary, Duration::ZERO);
        let out = state.pointer_move(&laid, Point { x: 100, y: thumb.y + 40 });
        assert!(!out.changed);
        assert_eq!(state.scroll.get(&scroll_key()).map_or(0, |o| o.y), 0);
    }
}
