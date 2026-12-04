use crate::*;
use std::collections::BTreeMap;
use std::time::Duration;

pub type OverlayId = Key;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Button {
    Primary,
    Secondary,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyInput {
    Tab,
    BackTab,
    Escape,
    /// Enter or Space: GTK's `activate` keys of a GtkButton and a GtkListBoxRow (`space`, `KP_Space`, `Return`,
    /// `ISO_Enter`, `KP_Enter`).
    Activate,
    Other(u32),
}
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Click(Key),
    SecondaryClick(Key, Point),
    DoubleClick(Key),
    DragStart(Key, Point),
    DragMove(Point),
    DragEnd(Option<Key>),
    DismissOverlay(OverlayId),
    Scrolled(Key, Offset),
}
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub actions: Vec<Action>,
    pub changed: bool,
    pub cursor: Cursor,
    pub tooltip: Option<(Key, String)>,
    pub key_route: Vec<Key>,
}
impl Default for Outcome {
    fn default() -> Self {
        Self {
            actions: Vec::new(),
            changed: false,
            cursor: Cursor::Arrow,
            tooltip: None,
            key_route: Vec::new(),
        }
    }
}
#[derive(Clone, Debug, Default)]
pub struct TreeState {
    pub scroll: ScrollOffsets,
    pub hover: Option<Key>,
    pub pressed: Option<Key>,
    pub focus: Option<Key>,
    /// The focus is shown (GTK's `:focus-visible`): the keyboard walk (Tab, Shift+Tab) moved it; a press of a pointer
    /// button hides it again, and so does the owner of the keyboard when the walk loses it.
    pub focus_visible: bool,
    /// How the shown focus is drawn on its node; none: it is not drawn.
    pub focus_ring: Option<Stroke>,
    /// The ring on a node filled with the ring's own colour (the accent), drawn inside its edge; none: `focus_ring`
    /// stands out of the node's edge there instead.
    pub focus_ring_on_accent: Option<Stroke>,
    pub capture: Option<Key>,
    pub overlays: Vec<OverlayId>,
    pub focus_fallback: Option<Key>,
    pub overlay_dim: BTreeMap<OverlayId, Color>,
    down: Option<(Key, Point)>,
    last_click: Option<(Key, Duration)>,
    /// The scroll thumb held by the pointer: the pointer takes the events until the button goes up.
    bar_drag: Option<BarDrag>,
    /// The last point the tree heard the pointer at (a move, a button, the wheel); none since it left the window or went to
    /// a node of its own. Each layout lights the node under it (`hover_in`).
    pointer: Option<Point>,
    /// The scroll nodes' bars: shown, swelled, fading (`bars.rs`).
    pub bars: crate::Bars,
}
/// A held scroll thumb: the scroll node it belongs to and where on the thumb (along the bar) the pointer took it.
#[derive(Clone, Copy, Debug)]
struct BarDrag {
    scroll: Key,
    grab: i32,
}
/// The geometry of a scroll node's bar as the layout built it, along the scrolling axis.
struct Bar {
    vertical: bool,
    track: RectPx,
    thumb: RectPx,
}
impl Bar {
    fn along(&self, rect: RectPx) -> (i32, i32) {
        if self.vertical { (rect.y, rect.h) } else { (rect.x, rect.w) }
    }
    fn pointer(&self, point: Point) -> i32 {
        if self.vertical { point.y } else { point.x }
    }
}
fn bar_of(laid: &Laid, scroll: Key) -> Option<Bar> {
    let item = laid.get(scroll)?;
    let spec = item.scroll_spec.filter(|s| !s.external)?;
    let track = laid.get(scroll.service(1))?;
    let thumb = laid.get(scroll.service(2))?;
    Some(Bar { vertical: !matches!(spec.axis, ScrollAxis::Horizontal), track: track.rect, thumb: thumb.rect })
}
fn contains(rect: RectPx, p: Point) -> bool {
    p.x >= rect.x && p.y >= rect.y && p.x < rect.right() && p.y < rect.bottom()
}
fn descendant(laid: &Laid, mut index: usize, parent: usize) -> bool {
    loop {
        if index == parent {
            return true;
        }
        match laid.items[index].parent {
            Some(next) => index = next,
            None => return false,
        }
    }
}
/// The item or one of the nodes it lies in takes no pointer (`Behave::no_pointer`).
fn takes_no_pointer(laid: &Laid, mut index: usize) -> bool {
    loop {
        let item = &laid.items[index];
        if item.behave.no_pointer {
            return true;
        }
        match item.parent {
            Some(next) => index = next,
            None => return false,
        }
    }
}
fn top_modal(laid: &Laid) -> Option<usize> {
    laid.modal_top
}
pub fn hit(laid: &Laid, point: Point) -> Vec<Key> {
    hit_with(laid, point, false)
}
/// `hit`; `through_bars` — the scroll bar's thumb is not hit either (as its track never is): the node under it is. A
/// finger's tap goes so (`TreeState::button_by`).
fn hit_with(laid: &Laid, point: Point, through_bars: bool) -> Vec<Key> {
    let modal = top_modal(laid);
    let bin = laid.hit_bins.get(&point.y.div_euclid(32));
    let local = bin.map_or(&[][..], Vec::as_slice);
    let mut local_len = local.len();
    let mut global_len = laid.hit_global.len();
    while local_len > 0 || global_len > 0 {
        let local_index = local.get(local_len.wrapping_sub(1)).copied();
        let global_index = laid.hit_global.get(global_len.wrapping_sub(1)).copied();
        let index = if local_index >= global_index {
            local_len -= 1;
            local_index.unwrap()
        } else {
            global_len -= 1;
            global_index.unwrap()
        };
        let item = &laid.items[index];
        if item.culled
            || item.kind_tag == KindTag::ScrollTrack
            || (through_bars && item.kind_tag == KindTag::ScrollThumb)
            || !contains(item.rect.intersect(item.clip), point)
        {
            continue;
        }
        // The top modal branch shuts off what is painted under it (the items before it), not what is painted over it:
        // the items are in paint order, so a branch after the modal one (a toast drawn over a dialog) is hit as it is seen.
        if modal.is_some_and(|m| index < m) || takes_no_pointer(laid, index) {
            continue;
        }
        let mut path = Vec::with_capacity(item.depth + 1);
        let mut current = Some(index);
        while let Some(i) = current {
            path.push(laid.items[i].key);
            current = laid.items[i].parent;
        }
        return path;
    }
    Vec::new()
}
/// The tooltip of the chain under the pointer: the nearest node that has one. A disabled node takes no hover, press or
/// focus, but says what it is (and why it does nothing), as any node does.
/// A tooltip that only repeats a text of its node (`Behave::tooltip_when_cut`) says nothing while that text is whole: the
/// node has none then, and the nodes around it do not lend theirs.
fn tooltip_of(laid: &Laid, chain: &[Key]) -> Option<(Key, String)> {
    let item = chain.iter().filter_map(|key| laid.get(*key)).find(|i| i.behave.tooltip.is_some())?;
    let shown = item.behave.tooltip_when_cut.is_none_or(|text| laid.get(text).is_some_and(|t| t.cut));
    item.behave.tooltip.as_ref().filter(|_| shown).map(|s| (item.key, s.clone()))
}
/// The tooltip at a point (what `Outcome::tooltip` of a pointer event there says), for a window that reads the pointer
/// before the tree's own handling of it.
pub fn tooltip_at(laid: &Laid, point: Point) -> Option<(Key, String)> {
    tooltip_of(laid, &hit(laid, point))
}
fn active<'a>(laid: &'a Laid, chain: &[Key], test: impl Fn(&Item) -> bool) -> Option<&'a Item> {
    chain
        .iter()
        .filter_map(|key| laid.get(*key))
        .find(|item| !item.behave.disabled && test(item))
}
/// The hover a layout lights: the node under the last known point of the pointer, as a move there would find it. While a
/// drag or a held thumb has the pointer, and when the tree has no point of it, the state's hover stays.
pub(crate) fn hover_in(laid: &Laid, state: &TreeState) -> Option<Key> {
    match state.pointer {
        Some(point) if state.capture.is_none() && state.bar_drag.is_none() => {
            let chain = hit(laid, point);
            // Over a terminal the pointer is the terminal's own: nothing of the tree around it is lit.
            if chain.first().and_then(|k| laid.get(*k)).is_some_and(|i| i.kind_tag == KindTag::Term) {
                return None;
            }
            active(laid, &chain, |i| i.behave.hover).map(|i| i.key)
        }
        _ => state.hover,
    }
}
/// The rest of what a layout puts under a still pointer, beside the hover (`hover_in`): the pointer's shape and the tooltip,
/// as a move to the same point would find them (`outcome_at`), with that point. `None` when the tree has no point of the
/// pointer, while a drag or a held thumb has it, and over a terminal (which shapes its own pointer).
pub fn still_pointer(laid: &Laid, state: &TreeState) -> Option<(Point, Outcome)> {
    let point = state.pointer.filter(|_| state.capture.is_none() && state.bar_drag.is_none())?;
    let chain = hit(laid, point);
    if chain.first().and_then(|k| laid.get(*k)).is_some_and(|i| i.kind_tag == KindTag::Term) {
        return None;
    }
    Some((point, state.outcome_at(laid, &chain)))
}
impl TreeState {
    /// The scroll node whose thumb the pointer holds.
    pub fn held_bar(&self) -> Option<Key> {
        self.bar_drag.map(|d| d.scroll)
    }
    pub fn set_focus_fallback(&mut self, key: Key) {
        self.focus_fallback = Some(key);
    }
    pub fn open_overlay(&mut self, id: OverlayId) {
        if !self.overlays.contains(&id) {
            self.overlays.push(id);
        }
    }
    pub fn close_overlay(&mut self, id: OverlayId) {
        self.overlays.retain(|&open| open != id);
    }
    pub fn set_overlay_dim(&mut self, id: OverlayId, color: Color) {
        self.overlay_dim.insert(id, color);
    }
    fn outcome_at(&self, laid: &Laid, chain: &[Key]) -> Outcome {
        let mut out = Outcome::default();
        if let Some(item) = active(laid, chain, |i| i.behave.cursor != Cursor::Arrow) {
            out.cursor = item.behave.cursor;
        }
        out.tooltip = tooltip_of(laid, chain);
        out
    }
    /// Moves the scroll node to `target` (kept inside its limits like the wheel's) and tells the window, if that moved it.
    fn scroll_to(&mut self, laid: &Laid, key: Key, target: Offset, out: &mut Outcome) {
        let Some(item) = laid.get(key) else { return };
        let (Some(spec), Some(content)) = (item.scroll_spec, item.content_size) else { return };
        let previous = self.scroll.get(&key).copied().unwrap_or_default();
        let next = clamp_scroll(target, content, item.scroll_viewport.unwrap_or(item.rect.size()), spec.axis);
        if next != previous {
            self.scroll.insert(key, next);
            out.actions.push(Action::Scrolled(key, Offset { x: next.x - previous.x, y: next.y - previous.y }));
            out.changed = true;
        }
    }
    /// The offset (along the bar's axis) at which the thumb starts at `start`.
    fn offset_at_thumb(laid: &Laid, scroll: Key, bar: &Bar, start: i32) -> Option<i32> {
        let item = laid.get(scroll)?;
        let (content, seen) = (item.content_size?, item.scroll_viewport?);
        // The trough is shorter than the view (its ends' margins): the thumb's travel stands for the scroll's range.
        let (track_start, lane) = bar.along(bar.track);
        let (_, thumb_len) = bar.along(bar.thumb);
        let (total, viewport) = if bar.vertical { (content.h, seen.h) } else { (content.w, seen.w) };
        let travel = lane - thumb_len;
        if travel <= 0 || total <= viewport {
            return None;
        }
        let shift = i64::from((start - track_start).clamp(0, travel));
        let range = i64::from(total - viewport);
        Some(((shift * range + i64::from(travel) / 2) / i64::from(travel)) as i32)
    }
    fn with_axis(bar: &Bar, previous: Offset, along: i32) -> Offset {
        if bar.vertical { Offset { x: previous.x, y: along } } else { Offset { x: along, y: previous.y } }
    }
    /// A primary press on a scroll bar: on the thumb the pointer takes it, on the track the node scrolls a page towards the
    /// press. The row under the track gets nothing. Whether the press was one is the answer.
    fn bar_press(&mut self, laid: &Laid, chain: &[Key], point: Point, out: &mut Outcome) -> bool {
        let thumb = chain.first().and_then(|k| laid.get(*k)).filter(|i| i.kind_tag == KindTag::ScrollThumb);
        let scroll = match thumb {
            Some(item) => item.parent.map(|p| laid.items[p].key),
            None => laid
                .items
                .iter()
                .find(|i| {
                    i.kind_tag == KindTag::ScrollTrack
                        && !i.culled
                        && contains(i.rect.intersect(i.clip), point)
                        && i.parent.is_some_and(|p| chain.contains(&laid.items[p].key))
                })
                .and_then(|i| i.parent)
                .map(|p| laid.items[p].key),
        };
        let Some(scroll) = scroll else { return false };
        let Some(bar) = bar_of(laid, scroll) else { return false };
        let pointer = bar.pointer(point);
        let (thumb_start, _) = bar.along(bar.thumb);
        if thumb.is_some() {
            self.bar_drag = Some(BarDrag { scroll, grab: pointer - thumb_start });
            return true;
        }
        // A page is the view (the adjustment's page size), not the trough.
        let Some(seen) = laid.get(scroll).and_then(|i| i.scroll_viewport) else { return true };
        let page = if bar.vertical { seen.h } else { seen.w };
        let previous = self.scroll.get(&scroll).copied().unwrap_or_default();
        let along = if bar.vertical { previous.y } else { previous.x };
        let page = if pointer < thumb_start { -page } else { page };
        self.scroll_to(laid, scroll, Self::with_axis(&bar, previous, along.saturating_add(page)), out);
        true
    }
    pub fn pointer_move(&mut self, laid: &Laid, point: Point) -> Outcome {
        self.pointer = Some(point);
        let chain = hit(laid, point);
        let mut out = self.outcome_at(laid, &chain);
        if let Some(BarDrag { scroll, grab }) = self.bar_drag {
            if let Some(bar) = bar_of(laid, scroll) {
                if let Some(along) = Self::offset_at_thumb(laid, scroll, &bar, bar.pointer(point) - grab) {
                    let previous = self.scroll.get(&scroll).copied().unwrap_or_default();
                    self.scroll_to(laid, scroll, Self::with_axis(&bar, previous, along), &mut out);
                }
            }
            return out;
        }
        if let Some(key) = self.capture {
            out.actions.push(Action::DragMove(point));
            out.cursor = laid.get(key).map_or(Cursor::Arrow, |i| i.behave.cursor);
            return out;
        }
        if let Some((key, down)) = self.down {
            if laid.get(key).is_some_and(|i| i.behave.drag) {
                let dx = i64::from(point.x) - i64::from(down.x);
                let dy = i64::from(point.y) - i64::from(down.y);
                if dx * dx + dy * dy > 16 {
                    // The move that leaves the threshold is the drag's first move too: a drag of one move changes something.
                    self.capture = Some(key);
                    out.actions.push(Action::DragStart(key, down));
                    out.actions.push(Action::DragMove(point));
                    return out;
                }
            }
        }
        let next = active(laid, &chain, |i| i.behave.hover).map(|i| i.key);
        if self.hover != next {
            out.changed = [self.hover, next].into_iter().flatten().any(|k| {
                laid.get(k).is_some_and(|i| {
                    // A hover flag alone need not change any pixels.
                    i.fill_hover_changes()
                })
            });
            self.hover = next;
        }
        out
    }
    /// The pointer's event went to a node that takes the pointer itself (the terminal): `Some` — where it is, over that
    /// node; `None` — the node holds it elsewhere (a held button). The tree lights nothing for it now, but a node of the
    /// tree's own that a later layout puts under that point (a toast over the terminal) is lit at once (`hover_in`).
    pub fn pointer_on_node(&mut self, point: Option<Point>) {
        self.pointer = point;
    }
    /// Only the look of a press: the clickable node at `point` is drawn pressed, and nothing else happens — no press is
    /// held (its release clicks nothing), no focus moves, no overlay is dismissed. A finger that stands still may yet
    /// become a scroll; its tap is the pointer's own press and release at the lift. Nothing while a real press is held.
    pub fn show_pressed(&mut self, laid: &Laid, point: Point) -> Outcome {
        let mut out = Outcome::default();
        if self.down.is_some() || self.capture.is_some() {
            return out;
        }
        let chain = hit(laid, point);
        let Some(item) = active(laid, &chain, |i| i.behave.click) else { return out };
        if self.pressed != Some(item.key) {
            let old = self.pressed.and_then(|k| laid.get(k)).is_some_and(Item::fill_pressed_changes);
            self.pressed = Some(item.key);
            out.changed = old || item.fill_pressed_changes();
        }
        out
    }
    /// The look of a press `show_pressed` gave goes (a real press keeps its own).
    pub fn drop_shown_pressed(&mut self, laid: &Laid) -> Outcome {
        let mut out = Outcome::default();
        if self.down.is_some() {
            return out;
        }
        if let Some(key) = self.pressed.take() {
            out.changed = laid.get(key).is_some_and(Item::fill_pressed_changes);
        }
        out
    }
    pub fn pointer_leave(&mut self, laid: &Laid) -> Outcome {
        let changed = self
            .hover
            .and_then(|k| laid.get(k))
            .is_some_and(Item::fill_hover_changes)
            || self
                .pressed
                .and_then(|k| laid.get(k))
                .is_some_and(Item::fill_pressed_changes);
        let mut out = Outcome {
            changed,
            ..Outcome::default()
        };
        if self.capture.is_some() {
            out.actions.push(Action::DragEnd(None));
        }
        self.hover = None;
        self.pointer = None;
        self.pressed = None;
        self.capture = None;
        self.down = None;
        self.bar_drag = None;
        out
    }
    pub fn button(
        &mut self,
        laid: &Laid,
        pressed: bool,
        point: Point,
        which: Button,
        now: Duration,
    ) -> Outcome {
        self.button_by(laid, pressed, point, which, now, false)
    }
    /// `button`, told whose press it is: `finger` — a finger's tap (the window's synthetic press). The scroll bar is a
    /// pointer's thing: a finger's press neither takes its thumb nor scrolls a page on its track, it is a press on what
    /// lies under it (a finger scrolls by moving, not by the bar).
    pub fn button_by(
        &mut self,
        laid: &Laid,
        pressed: bool,
        point: Point,
        which: Button,
        now: Duration,
        finger: bool,
    ) -> Outcome {
        self.pointer = Some(point);
        let chain = hit_with(laid, point, finger);
        let mut out = self.outcome_at(laid, &chain);
        if pressed {
            // A press of the pointer hides the focus the keyboard walk showed (GTK's `:focus-visible` goes on a click).
            if std::mem::take(&mut self.focus_visible) {
                out.changed = true;
            }
            if chain.is_empty() {
                if let Some(id) = self
                    .overlays
                    .last()
                    .copied()
                    .or_else(|| top_modal(laid).map(|i| laid.items[i].key))
                {
                    out.actions.push(Action::DismissOverlay(id));
                }
                return out;
            }
            if which == Button::Secondary {
                if let Some(item) = active(laid, &chain, |i| i.behave.click) {
                    out.actions.push(Action::SecondaryClick(item.key, point));
                }
                return out;
            }
            if !finger && self.bar_press(laid, &chain, point, &mut out) {
                return out;
            }
            if let Some(item) = active(laid, &chain, |i| i.behave.click || i.behave.drag) {
                self.down = Some((item.key, point));
                if item.behave.click {
                    self.pressed = Some(item.key);
                    out.changed = item.fill_pressed_changes();
                }
                if item.behave.focus {
                    self.focus = Some(item.key);
                }
            }
        } else if which == Button::Primary {
            if self.bar_drag.take().is_some() {
                return out;
            }
            if let Some(captured) = self.capture.take() {
                out.actions.push(Action::DragEnd(chain.first().copied()));
                self.down = None;
                out.changed = self
                    .pressed
                    .and_then(|k| laid.get(k))
                    .is_some_and(Item::fill_pressed_changes);
                self.pressed = None;
                self.last_click = None;
                if laid.get(captured).is_none() {
                    self.capture = None;
                }
                return out;
            }
            if let Some((key, _)) = self.down.take() {
                if self.pressed == Some(key) && chain.contains(&key) {
                    let double = self.last_click.is_some_and(|(old, then)| {
                        old == key
                            && now
                                .checked_sub(then)
                                .is_some_and(|elapsed| elapsed <= Duration::from_millis(400))
                    });
                    out.actions.push(if double {
                        Action::DoubleClick(key)
                    } else {
                        Action::Click(key)
                    });
                    self.last_click = if double { None } else { Some((key, now)) };
                }
            }
            out.changed = self
                .pressed
                .and_then(|k| laid.get(k))
                .is_some_and(Item::fill_pressed_changes);
            self.pressed = None;
        }
        out
    }
    pub fn wheel(&mut self, laid: &Laid, point: Point, dx: i32, dy: i32) -> Outcome {
        self.wheel_with(laid, point, |_, _| (dx, dy))
    }
    /// The wheel at `point`, its move in each scroll it reaches made by `delta` from that scroll's key and its viewport (device
    /// px): a step of the wheel goes as far as the scroll's own page makes it (GTK's step is `page_size^(2/3)`).
    pub fn wheel_with(&mut self, laid: &Laid, point: Point, delta: impl Fn(Key, SizePx) -> (i32, i32)) -> Outcome {
        self.pointer = Some(point);
        let chain = hit(laid, point);
        let mut out = self.outcome_at(laid, &chain);
        for key in chain {
            let Some(item) = laid.get(key) else { continue };
            let (Some(spec), Some(content)) = (item.scroll_spec, item.content_size) else {
                continue;
            };
            let (dx, dy) = delta(key, item.scroll_viewport.unwrap_or(item.rect.size()));
            let delta = Offset { x: dx, y: dy };
            if spec.external {
                out.actions.push(Action::Scrolled(key, delta));
                return out;
            }
            let previous = self.scroll.get(&key).copied().unwrap_or_default();
            let target = Offset {
                x: previous.x.saturating_add(dx),
                y: previous.y.saturating_add(dy),
            };
            let next = clamp_scroll(
                target,
                content,
                item.scroll_viewport.unwrap_or(item.rect.size()),
                spec.axis,
            );
            if next != previous {
                self.scroll.insert(key, next);
                out.actions.push(Action::Scrolled(key, delta));
                out.changed = true;
                return out;
            }
        }
        out
    }
    pub fn key(&mut self, laid: &Laid, input: KeyInput) -> Outcome {
        match input {
            KeyInput::Tab => self.focus_next(laid),
            KeyInput::BackTab => self.focus_prev(laid),
            KeyInput::Escape => {
                let mut out = Outcome::default();
                if let Some(id) = self
                    .overlays
                    .last()
                    .copied()
                    .or_else(|| top_modal(laid).map(|i| laid.items[i].key))
                {
                    out.actions.push(Action::DismissOverlay(id));
                }
                out
            }
            // The node the walk shows the focus on is clicked, as a press and a release of the pointer on it would click it
            // (a GtkButton is pressed, a GtkListBoxRow activated). A focus that is not shown (a click took the ring away), a
            // node that takes no click, a dimmed one or one under a modal branch: nothing.
            KeyInput::Activate => {
                let mut out = Outcome::default();
                let modal = top_modal(laid);
                let shown = self.focus.filter(|_| self.focus_visible);
                if let Some(i) = shown.and_then(|key| laid.index.get(&key).copied()) {
                    let item = &laid.items[i];
                    if item.behave.click && !item.behave.disabled && modal.is_none_or(|m| descendant(laid, i, m)) {
                        out.actions.push(Action::Click(item.key));
                    }
                }
                out
            }
            KeyInput::Other(_) => {
                let mut out = Outcome::default();
                let mut current = self.focus.and_then(|key| laid.index.get(&key).copied());
                let modal = top_modal(laid);
                while let Some(i) = current {
                    if modal.is_some_and(|m| !descendant(laid, i, m)) {
                        break;
                    }
                    out.key_route.push(laid.items[i].key);
                    current = laid.items[i].parent;
                }
                out
            }
        }
    }
    pub fn focus_next(&mut self, laid: &Laid) -> Outcome {
        self.focus_step(laid, false)
    }
    pub fn focus_prev(&mut self, laid: &Laid) -> Outcome {
        self.focus_step(laid, true)
    }
    fn focus_step(&mut self, laid: &Laid, reverse: bool) -> Outcome {
        let modal = top_modal(laid);
        let stops: Vec<_> = laid
            .items
            .iter()
            .enumerate()
            .filter(|(i, item)| {
                item.behave.tab_stop
                    && !item.behave.disabled
                    && modal.is_none_or(|m| descendant(laid, *i, m))
            })
            .map(|(_, item)| item.key)
            .collect();
        let mut out = Outcome::default();
        if stops.is_empty() {
            return out;
        }
        let current = self
            .focus
            .and_then(|key| stops.iter().position(|&k| k == key));
        let next = match (current, reverse) {
            (Some(i), false) => (i + 1) % stops.len(),
            (Some(0), true) | (None, true) => stops.len() - 1,
            (Some(i), true) => i - 1,
            (None, false) => 0,
        };
        self.focus = Some(stops[next]);
        self.focus_visible = true;
        out.changed = true;
        if laid.get(stops[next]).is_some_and(|item| item.behave.takes_keys) {
            out.actions.push(Action::Click(stops[next]));
        }
        out
    }
}
impl Item {
    fn fill_hover_changes(&self) -> bool {
        self.hover_paints
    }
    fn fill_pressed_changes(&self) -> bool {
        self.pressed_paints
    }
}
pub fn reconcile(state: &mut TreeState, laid: &Laid) {
    // The layout lit what lies under the pointer now (`hover_in`): that is the hover.
    state.hover = laid.hover;
    if state
        .focus
        .is_some_and(|key| !laid.index.contains_key(&key))
    {
        state.focus = state
            .focus_fallback
            .filter(|key| laid.index.contains_key(key));
    }
    if state
        .hover
        .is_some_and(|key| !laid.index.contains_key(&key))
    {
        state.hover = None;
    }
    if state
        .pressed
        .is_some_and(|key| !laid.index.contains_key(&key))
    {
        state.pressed = None;
        state.down = None;
    }
    if state.bar_drag.is_some_and(|d| bar_of(laid, d.scroll).is_none()) {
        state.bar_drag = None;
    }
    if state
        .capture
        .is_some_and(|key| !laid.index.contains_key(&key))
    {
        state.capture = None;
        state.down = None;
    }
    state.overlays.retain(|key| laid.index.contains_key(key));
    let mut scroll = BTreeMap::new();
    for item in &laid.items {
        if let (Some(spec), Some(content)) = (item.scroll_spec, item.content_size) {
            if !spec.external {
                let offset = state.scroll.get(&item.key).copied().unwrap_or_default();
                scroll.insert(
                    item.key,
                    clamp_scroll(
                        offset,
                        content,
                        item.scroll_viewport.unwrap_or(item.rect.size()),
                        spec.axis,
                    ),
                );
            }
        }
    }
    state.scroll = scroll;
}
