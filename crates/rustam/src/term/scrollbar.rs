//! The terminal's scrollbar: always shown beside the cells, never over them, like the old hub's `ScrolledWindow`
//! (vertical policy Always, overlay scrolling off, `terminal.rs:232-240`). Colours and sizes from `.terminal-scroller`
//! (`data/style.css:43-45`): a black trough with a 1 px #1f1f1f line on its left, an 8 px slider #3a4048 with 4 px
//! corners, #5a6068 under the pointer. The 3 px around the slider are the GTK theme's slider margin.
//!
//! The slider follows the history the way GTK places it for VTE's adjustment: the page is the screen, the range is the
//! history plus the screen.

use std::time::{Duration, Instant};

use super::Pane;
use super::behave::{BTN_LEFT, BTN_MIDDLE};
use crate::app::{Canvas, Cx, Rect, edge_px};

/// Logical px of the strip: the line, a gap, the slider, a gap.
const LINE: u32 = 1;
const GAP: u32 = 3;
const SLIDER: u32 = 8;
const WIDTH: u32 = LINE + GAP + SLIDER + GAP;
const RADIUS: u32 = 4;
/// The shortest slider, logical px: four times the theme's `min-height` of 8 (the owner's word 26.11: easy to take with
/// the pointer). The travel (lane − length) stands for the whole history (`drag_offset`).
const MIN_LEN: u32 = 32;
const TROUGH: [u8; 4] = [0x00, 0x00, 0x00, 255];
const LINE_COLOUR: [u8; 4] = [0x1f, 0x1f, 0x1f, 255];
const SLIDER_COLOUR: [u8; 4] = [0x3a, 0x40, 0x48, 255];
const SLIDER_HOT: [u8; 4] = [0x5a, 0x60, 0x68, 255];
/// GTK's paging while the trough is held (`gtkrange.c`, `gtk_range_add_step_timer`): a page at the press, then
/// `initial_timeout` after `TIMEOUT_INITIAL` = 500 ms starts a `TIMEOUT_REPEAT` = 250 ms timer whose every run is a
/// page. So the second page comes 750 ms after the press, and one every 250 ms after it until the release.
pub(super) const PAGE_FIRST_REPEAT: Duration = Duration::from_millis(500 + 250);
pub(super) const PAGE_REPEAT: Duration = Duration::from_millis(250);

/// The strip's width in device px.
pub(super) fn width(scale120: u32) -> i32 {
    edge_px(WIDTH, scale120) as i32
}

/// What the bar shows. The pane takes it from the core when it takes a frame; a change marks the strip, nothing else does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct View {
    /// Lines of history above the screen.
    pub history: usize,
    /// How far the view is scrolled up into the history, lines.
    pub offset: usize,
    pub rows: u16,
    /// The alternate screen: no history, the slider fills the lane (`span`).
    pub alt: bool,
    /// The pointer is over the slider or drags it.
    pub hot: bool,
}

/// The strip at the right edge of the node's rectangle.
pub(super) fn strip(rect: Rect, scale120: u32) -> Rect {
    Rect::new((rect.x1 - width(scale120)).max(rect.x0), rect.y0, rect.x1, rect.y1)
}

/// The lane the slider runs in: the strip without its line and gaps.
fn lane(strip: Rect, scale120: u32) -> Rect {
    let px = |v: u32| edge_px(v, scale120) as i32;
    let x0 = (strip.x0 + px(LINE + GAP)).min(strip.x1);
    let y0 = (strip.y0 + px(GAP)).min(strip.y1);
    Rect::new(x0, y0, (x0 + px(SLIDER)).min(strip.x1), (strip.y1 - px(GAP)).max(y0))
}

/// The slider along a lane of `lane` px: `(top, length)`. Length = lane × rows / (history + rows), at least `min_len`;
/// top = (history − offset) × (lane − length) / history. No history: the whole lane. The alternate screen has no history
/// either: the whole lane, as VTE's adjustment there (lower = the screen's first row, upper − lower = the page) and GTK's
/// range, whose slider a scrollbar always shows (`gtkrange.c`: visible when `upper != lower || !GTK_IS_SCALE`), long
/// trough × page / (upper − lower). `None` only for a lane with no room.
pub(super) fn span(lane: i32, view: View, min_len: i32) -> Option<(i32, i32)> {
    if lane <= 0 {
        return None;
    }
    let view = if view.alt { View { history: 0, offset: 0, ..view } } else { view };
    let total = view.history as i64 + i64::from(view.rows);
    let len = if total == 0 { lane } else { (i64::from(lane) * i64::from(view.rows) / total) as i32 };
    let len = len.max(min_len).min(lane);
    if view.history == 0 {
        return Some((0, len));
    }
    let above = (view.history - view.offset.min(view.history)) as i64;
    Some(((above * i64::from(lane - len) / view.history as i64) as i32, len))
}

/// The slider's rectangle, `None` only when the lane has no room.
pub(super) fn thumb(strip: Rect, view: View, scale120: u32) -> Option<Rect> {
    let lane = lane(strip, scale120);
    let (top, len) = span(lane.height(), view, edge_px(MIN_LEN, scale120) as i32)?;
    Some(Rect::new(lane.x0, lane.y0 + top, lane.x1, lane.y0 + top + len))
}

/// What a change of the bar from `was` to `now` repaints in the strip: the slider's old place and its new one, the
/// only parts of the strip a view can change (the trough and its line never do). Nothing when the slider keeps its
/// place and its colour, as when a grown history moves it by less than a pixel; only its place when just the
/// highlight changed. The two are marked apart: the damage set joins them when they touch.
pub(super) fn changed(strip: Rect, was: View, now: View, scale120: u32) -> [Option<Rect>; 2] {
    let old = thumb(strip, was, scale120);
    let new = thumb(strip, now, scale120);
    match (old == new, was.hot == now.hot) {
        (true, true) => [None, None],
        (true, false) => [new, None],
        (false, _) => [old, new],
    }
}

/// Where a press on the strip lands, against the slider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hit {
    Thumb,
    /// Above the slider: towards older lines.
    Above,
    Below,
}

/// A press at the height `y` (device px) of the strip; `None` when there is no slider.
pub(super) fn hit(strip: Rect, view: View, scale120: u32, y: f64) -> Option<Hit> {
    let thumb = thumb(strip, view, scale120)?;
    Some(if y < f64::from(thumb.y0) {
        Hit::Above
    } else if y >= f64::from(thumb.y1) {
        Hit::Below
    } else {
        Hit::Thumb
    })
}

/// The view's offset while the slider is dragged: the press was at `from_y` with the view at `from_offset`, the pointer
/// is at `y` now. The slider's travel (lane − length) stands for the whole history.
pub(super) fn drag_offset(strip: Rect, view: View, scale120: u32, from_offset: usize, from_y: f64, y: f64) -> usize {
    let lane = lane(strip, scale120);
    let Some((_, len)) = span(lane.height(), view, edge_px(MIN_LEN, scale120) as i32) else { return from_offset };
    let travel = lane.height() - len;
    if travel <= 0 || view.history == 0 {
        return from_offset;
    }
    let history = view.history as f64;
    let above = (history - from_offset.min(view.history) as f64) + (y - from_y) * history / f64::from(travel);
    let above = above.round().clamp(0.0, history) as usize;
    view.history - above
}

/// The view's offset when a press at the height `y` (device px) warps the slider there: the slider's middle comes under
/// the press, held inside the lane (GTK's `gtk-primary-button-warps-slider`, on by default and in the owner's settings).
pub(super) fn warp_offset(strip: Rect, view: View, scale120: u32, y: f64) -> usize {
    let lane = lane(strip, scale120);
    let Some((_, len)) = span(lane.height(), view, edge_px(MIN_LEN, scale120) as i32) else { return view.offset };
    let travel = lane.height() - len;
    if travel <= 0 || view.history == 0 {
        return view.offset;
    }
    let top = (y - f64::from(lane.y0) - f64::from(len) / 2.0).clamp(0.0, f64::from(travel));
    let above = (top * view.history as f64 / f64::from(travel)).round() as usize;
    view.history - above.min(view.history)
}

/// Draw the strip: the trough, its line on the left, the slider.
pub(super) fn paint(canvas: &mut Canvas<'_>, strip: Rect, view: View, scale120: u32) {
    canvas.fill_rect(strip, TROUGH);
    let line = edge_px(LINE, scale120) as i32;
    canvas.fill_rect(Rect::new(strip.x0, strip.y0, (strip.x0 + line).min(strip.x1), strip.y1), LINE_COLOUR);
    if let Some(thumb) = thumb(strip, view, scale120) {
        let colour = if view.hot { SLIDER_HOT } else { SLIDER_COLOUR };
        canvas.rounded_rect(thumb, edge_px(RADIUS, scale120), colour, colour, 0.0);
    }
}

impl Pane {
    fn bar_strip(&self) -> Rect {
        strip(self.rect, self.scale120)
    }

    /// The bar as the core stands now, with the highlight it has.
    fn bar_now(&self) -> View {
        View {
            history: self.core.history_len(),
            offset: self.core.display_offset(),
            rows: self.core.size().1,
            alt: self.core.modes().alt_screen,
            hot: self.bar.hot,
        }
    }

    /// Take the core's history and view into the bar when a frame is taken: a change marks what it changes of the
    /// strip ([`changed`]) and nothing else. `true`: something was marked.
    pub(super) fn sync_bar(&mut self, cx: &mut Cx) -> bool {
        let now = self.bar_now();
        if now == self.bar {
            return false;
        }
        let was = std::mem::replace(&mut self.bar, now);
        self.mark_bar_change(was, cx)
    }

    fn set_hot(&mut self, hot: bool, cx: &mut Cx) {
        if self.bar.hot != hot {
            let was = self.bar;
            self.bar.hot = hot;
            self.mark_bar_change(was, cx);
        }
    }

    /// Mark what the bar's change from `was` to the bar it has now repaints. `true`: something was marked.
    fn mark_bar_change(&self, was: View, cx: &mut Cx) -> bool {
        let mut marked = false;
        for r in changed(self.bar_strip(), was, self.bar, self.scale120).into_iter().flatten() {
            cx.mark(r);
            marked = true;
        }
        marked
    }

    /// The pointer stands on the strip.
    pub(super) fn over_bar(&self) -> bool {
        let s = self.bar_strip();
        let (x, y) = self.pointer;
        x >= f64::from(s.x0) && x < f64::from(s.x1) && y >= f64::from(s.y0) && y < f64::from(s.y1)
    }

    fn over_thumb(&self) -> bool {
        self.over_bar() && hit(self.bar_strip(), self.bar, self.scale120, self.pointer.1) == Some(Hit::Thumb)
    }

    /// The pointer moved (already in `self.pointer`): a drag of the slider moves the view, otherwise the highlight
    /// follows the pointer. `true`: the move belongs to the drag.
    pub(super) fn bar_motion(&mut self, cx: &mut Cx) -> bool {
        let Some((from_y, from_offset)) = self.bar_drag else {
            let hot = self.over_thumb();
            self.set_hot(hot, cx);
            return false;
        };
        let now = self.bar_now();
        let target = drag_offset(self.bar_strip(), now, self.scale120, from_offset, from_y, self.pointer.1);
        let delta = (target as i64 - now.offset as i64).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        if delta != 0 {
            self.scroll_view(delta);
        }
        true
    }

    /// The pointer left the node: the press held on the bar is let go as at its release (the slider's drag and the
    /// paging end; GTK's range stops scrolling when its drag gesture ends), and the highlight goes.
    pub(super) fn bar_leave(&mut self, cx: &mut Cx) {
        self.bar_pressed = None;
        self.bar_drag = None;
        self.bar_repeat = None;
        self.set_hot(false, cx);
    }

    /// A press on the trough that pages (Shift+left, middle): a screen now, more while the button is held
    /// (`PAGE_FIRST_REPEAT`, `PAGE_REPEAT`). `older`: towards older lines.
    fn page_held(&mut self, older: bool, cx: &mut Cx) {
        self.page(older);
        self.bar_repeat = Some((older, cx.now() + PAGE_FIRST_REPEAT));
        self.request_timer(cx);
    }

    fn page(&mut self, older: bool) {
        let page = i32::from(self.core.size().1);
        self.scroll_view(if older { page } else { -page });
    }

    /// The node's timer came: the held trough pages once more when its time has come.
    pub(super) fn bar_repeat_step(&mut self, now: Instant) {
        let Some((older, due)) = self.bar_repeat else { return };
        if now >= due {
            self.page(older);
            self.bar_repeat = Some((older, now + PAGE_REPEAT));
        }
    }

    /// When the held trough pages next, while it is held.
    pub(super) fn bar_repeat_due(&self) -> Option<Instant> {
        self.bar_repeat.map(|(_, due)| due)
    }

    /// A button on the strip, or the release of a press made there. `true`: the bar took it (it goes neither to the
    /// selection nor to the program). As GTK's range with `gtk-primary-button-warps-slider` on (`gtkrange.c`,
    /// `gtk_range_click_gesture_pressed`): left or middle on the slider starts a drag; left on the trough warps the
    /// slider's middle to the press and drags it from there while the button is down; Shift+left and middle on the
    /// trough page the view towards the press, a screen at the press and more while the button is held (the direction
    /// is the press's, as GTK's `trough_click_forward`); the right button does nothing.
    pub(super) fn bar_button(&mut self, x: f64, y: f64, button: u32, pressed: bool, cx: &mut Cx) -> bool {
        self.pointer = self.device(x, y);
        if !pressed && self.bar_pressed == Some(button) {
            self.bar_pressed = None;
            self.bar_drag = None;
            self.bar_repeat = None;
            let hot = self.over_thumb();
            self.set_hot(hot, cx);
            return true;
        }
        if !self.over_bar() {
            return false;
        }
        if pressed && self.bar_pressed.is_none() && (button == BTN_LEFT || button == BTN_MIDDLE) {
            self.bar_pressed = Some(button);
            let warps = button == BTN_LEFT && !self.mods.shift;
            match hit(self.bar_strip(), self.bar, self.scale120, self.pointer.1) {
                Some(Hit::Thumb) => {
                    self.bar_drag = Some((self.pointer.1, self.core.display_offset()));
                    self.set_hot(true, cx);
                }
                Some(_) if warps => {
                    let now = self.bar_now();
                    let target = warp_offset(self.bar_strip(), now, self.scale120, self.pointer.1);
                    let delta = (target as i64 - now.offset as i64).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
                    if delta != 0 {
                        self.scroll_view(delta);
                    }
                    self.bar_drag = Some((self.pointer.1, target));
                    self.set_hot(true, cx);
                }
                Some(Hit::Above) => self.page_held(true, cx),
                Some(Hit::Below) => self.page_held(false, cx),
                None => {}
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(history: usize, offset: usize, rows: u16) -> View {
        View { history, offset, rows, alt: false, hot: false }
    }

    #[test]
    fn the_slider_fills_the_lane_without_history_and_on_the_alternate_screen() {
        assert_eq!(span(200, view(0, 0, 24), 8), Some((0, 200)));
        // the alternate screen has no history, as VTE's: the slider is the whole lane (it was not drawn at all, and a
        // program on that screen showed a black strip the owner could not see as a scrollbar)
        assert_eq!(span(200, View { alt: true, ..view(0, 0, 24) }, 8), Some((0, 200)));
        assert_eq!(span(200, View { alt: true, ..view(50, 7, 24) }, 8), Some((0, 200)));
        assert_eq!(span(0, view(0, 0, 24), 8), None);
    }

    #[test]
    fn the_slider_follows_history_and_offset_by_the_formula() {
        // 76 lines of history, 24 rows: the slider is 24 / 100 of the lane; travel 152 for 76 lines (2 px a line)
        assert_eq!(span(200, view(76, 0, 24), 8), Some((152, 48)));
        assert_eq!(span(200, view(76, 76, 24), 8), Some((0, 48)));
        assert_eq!(span(200, view(76, 38, 24), 8), Some((76, 48)));
        assert_eq!(span(200, view(76, 10, 24), 8), Some((66 * 152 / 76, 48)));
        // a long history: never shorter than the least length
        assert_eq!(span(200, view(10_000, 0, 24), 8), Some((192, 8)));
    }

    #[test]
    fn the_strip_and_its_slider_at_scale_one() {
        let strip = strip(Rect::new(0, 0, 315, 206), 120);
        assert_eq!(strip, Rect::new(300, 0, 315, 206));
        // lane: x from 1 + 3, 8 wide; y from 3 to 203
        assert_eq!(thumb(strip, view(0, 0, 24), 120), Some(Rect::new(304, 3, 312, 203)));
        assert_eq!(thumb(strip, view(76, 0, 24), 120), Some(Rect::new(304, 155, 312, 203)));
    }

    /// A long history: the slider is its shortest, 32 px (four times the theme's 8, the owner's word 26.11), and its whole
    /// travel is the whole history — a pixel of the pointer goes further the longer the history, and the end of the
    /// travel is its end. A lane shorter than that: the slider is the lane, and a drag moves nothing.
    #[test]
    fn the_shortest_slider_is_32_px_and_its_travel_is_the_whole_history() {
        let strip = strip(Rect::new(0, 0, 315, 206), 120);
        let long = view(10_000, 0, 24);
        assert_eq!(thumb(strip, long, 120), Some(Rect::new(304, 171, 312, 203)));
        // the lane is 200, the travel 168: 84 px up from the bottom is half the history, 168 all of it
        assert_eq!(drag_offset(strip, long, 120, 0, 180.0, 180.0 - 84.0), 5_000);
        assert_eq!(drag_offset(strip, long, 120, 0, 180.0, 180.0 - 168.0), 10_000);
        let short = super::strip(Rect::new(0, 0, 315, 30), 120);
        assert_eq!(thumb(short, long, 120).map(|t| t.height()), Some(24), "the whole lane of 30 − 2 × 3");
        assert_eq!(drag_offset(short, long, 120, 7, 10.0, 0.0), 7);
    }

    #[test]
    fn a_drag_over_half_the_travel_moves_the_view_over_half_the_history() {
        let strip = strip(Rect::new(0, 0, 315, 206), 120);
        let v = view(76, 0, 24);
        // travel 152 px: half of it up from the bottom is half of the history
        assert_eq!(drag_offset(strip, v, 120, 0, 180.0, 180.0 - 76.0), 38);
        assert_eq!(drag_offset(strip, v, 120, 0, 180.0, -1000.0), 76);
        assert_eq!(drag_offset(strip, v, 120, 0, 180.0, 1000.0), 0);
        assert_eq!(drag_offset(strip, view(0, 0, 24), 120, 0, 180.0, 0.0), 0);
    }

    #[test]
    fn a_change_repaints_only_the_old_and_the_new_place_of_the_slider() {
        let strip = strip(Rect::new(0, 0, 315, 206), 120);
        let at = |v: View| thumb(strip, v, 120);
        // a scroll moves it: both places, the trough and its line are left
        let (was, now) = (view(76, 0, 24), view(76, 38, 24));
        assert_eq!(changed(strip, was, now, 120), [at(was), at(now)]);
        assert_eq!(at(was), Some(Rect::new(304, 155, 312, 203)));
        // a grown history that moves it by less than a pixel: nothing
        assert_eq!(at(view(10_000, 0, 24)), at(view(10_001, 0, 24)));
        assert_eq!(changed(strip, view(10_000, 0, 24), view(10_001, 0, 24), 120), [None, None]);
        // the highlight alone: its place once
        let hot = View { hot: true, ..was };
        assert_eq!(changed(strip, was, hot, 120), [at(was), None]);
        // to and from the alternate screen: the place it leaves and the whole lane it takes, and back
        let alt = View { alt: true, ..was };
        assert_eq!(at(alt), Some(Rect::new(304, 3, 312, 203)));
        assert_eq!(changed(strip, was, alt, 120), [at(was), at(alt)]);
        assert_eq!(changed(strip, alt, was, 120), [at(alt), at(was)]);
        assert_eq!(changed(strip, alt, View { history: 90, ..alt }, 120), [None, None]);
    }

    #[test]
    fn a_press_is_above_on_or_below_the_slider() {
        let strip = strip(Rect::new(0, 0, 315, 206), 120);
        let v = view(76, 0, 24);
        assert_eq!(hit(strip, v, 120, 10.0), Some(Hit::Above));
        assert_eq!(hit(strip, v, 120, 160.0), Some(Hit::Thumb));
        assert_eq!(hit(strip, view(76, 76, 24), 120, 160.0), Some(Hit::Below));
        assert_eq!(hit(strip, View { alt: true, ..v }, 120, 160.0), Some(Hit::Thumb));
    }

    #[test]
    fn a_warp_puts_the_slider_middle_under_the_press_inside_the_lane() {
        let strip = strip(Rect::new(0, 0, 315, 206), 120);
        // lane 3..203, slider 48, travel 152 for 76 lines: the middle of the lane is half the history
        let v = view(76, 0, 24);
        assert_eq!(warp_offset(strip, v, 120, 103.0), 38);
        // the slider's middle at y: top = y − 3 − 24, two px a line
        assert_eq!(warp_offset(strip, v, 120, 3.0 + 24.0 + 20.0), 76 - 10);
        // beyond the ends: held at the oldest and the newest lines
        assert_eq!(warp_offset(strip, v, 120, 0.0), 76);
        assert_eq!(warp_offset(strip, v, 120, 205.0), 0);
        // nothing to warp without history or on the alternate screen
        assert_eq!(warp_offset(strip, view(0, 0, 24), 120, 50.0), 0);
        assert_eq!(warp_offset(strip, View { alt: true, ..view(76, 5, 24) }, 120, 50.0), 5);
    }
}
