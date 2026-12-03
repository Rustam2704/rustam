use crate::*;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

pub trait Painter {
    fn push_clip(&mut self, rect: RectPx, round: Option<f32>);
    fn pop_clip(&mut self);
    fn fill(&mut self, rect: RectPx, color: Color, radius: f32, opacity: f32);
    fn stroke(&mut self, rect: RectPx, stroke: &Stroke, radius: f32, opacity: f32);
    /// The line of `Style::underline` along the bottom of `rect`; a painter that knows its scale draws it as thick.
    fn underline(&mut self, rect: RectPx, stroke: &Stroke, opacity: f32) {
        let h = (stroke.width.round() as i32).clamp(1, rect.h.max(1));
        self.fill(RectPx { x: rect.x, y: rect.y + rect.h - h, w: rect.w, h }, stroke.color, 0.0, opacity);
    }
    fn text(&mut self, rect: RectPx, spec: &TextSpec, opacity: f32);
    fn image(&mut self, rect: RectPx, spec: &ImageSpec, opacity: f32);
    /// The film of `key` in `rect`, at `opacity` (its own and its ancestors', as a picture's).
    fn anim(&mut self, rect: RectPx, spec: &AnimSpec, key: Key, opacity: f32);
    /// The terminal of `spec` in `rect`, its part `damage`: every pixel of that part is drawn opaque (what lies under a
    /// terminal is not drawn first, `paint`).
    fn term(&mut self, rect: RectPx, spec: &TermSpec, damage: RectPx);
}

/// Whether `item` is a terminal that draws all of `dirty` itself (`Painter::term`: opaque): inside its visible box and under
/// no rounded clip of its own or of an ancestor.
fn covers(laid: &Laid, item: &Item, dirty: RectPx) -> bool {
    if item.kind_tag != KindTag::Term || item.round_clip.is_some() || visible(item).intersect(dirty) != dirty {
        return false;
    }
    let mut ancestor = item.parent;
    while let Some(index) = ancestor {
        if laid.items[index].round_clip.is_some() {
            return false;
        }
        ancestor = laid.items[index].parent;
    }
    true
}

fn node_at<'a>(root: &'a Node, path: &[usize]) -> Option<&'a Node> {
    let mut node = root;
    for &index in path {
        node = node.children.get(index)?;
    }
    Some(node)
}

fn chosen_fill(node: &Node, state: &TreeState, hover: Option<Key>) -> Option<Color> {
    let fills = node.style.fill.as_ref()?;
    Some(if node.behave.disabled {
        fills.disabled.unwrap_or(fills.normal)
    } else if state.pressed == Some(node.key) {
        fills.pressed.unwrap_or(fills.normal)
    } else if node.behave.selected {
        fills.selected.unwrap_or(fills.normal)
    } else if hover == Some(node.key) {
        fills.hover.unwrap_or(fills.normal)
    } else {
        fills.normal
    })
}

pub fn resolve(laid: &mut Laid, root: &Node, state: &TreeState) {
    laid.modal_top = None;
    laid.hit_bins.clear();
    laid.hit_global.clear();
    for (index, item) in laid.items.iter_mut().enumerate() {
        // A bar's items take the pointer; what it draws changes with time and is `bars_frame`'s (`Laid::bars`).
        if matches!(item.kind_tag, KindTag::ScrollTrack | KindTag::ScrollThumb) {
            item.fill = None;
            let mut hasher = DefaultHasher::new();
            (item.kind_tag as u8).hash(&mut hasher);
            item.paint_hash = hasher.finish();
            continue;
        }
        let Some(node) = node_at(root, &item.node) else {
            continue;
        };
        item.fill = chosen_fill(node, state, state.hover);
        item.ring = state.focus_ring.filter(|_| state.focus_visible && state.focus == Some(node.key)).map(|stroke| {
            // On a node filled with the accent the accent's ring would not show: libadwaita rings what stands on a
            // coloured ground with a light colour (its OSD ring, white) inside the edge, where no clip of a column cuts
            // it (`focus_ring_on_accent`); without one, the ring stands out of the edge (`outline-offset: 1px`).
            let on_accent = item.fill.is_some_and(|f| (f.r, f.g, f.b) == (stroke.color.r, stroke.color.g, stroke.color.b));
            match state.focus_ring_on_accent.filter(|_| on_accent) {
                Some(light) => Ring { stroke: light, outset: 0 },
                None => Ring { stroke, outset: if on_accent { stroke.width.ceil() as i32 + 1 } else { 0 } },
            }
        });
        item.opacity = node.style.opacity;
        item.behave = node.behave.clone();
        item.overlay = node.overlay;
        item.hover_paints = node.behave.hover
            && !node.behave.disabled
            && !node.behave.selected
            && node
                .style
                .fill
                .as_ref()
                .and_then(|f| f.hover)
                .is_some_and(|c| node.style.fill.as_ref().is_some_and(|f| c != f.normal));
        item.pressed_paints = node.behave.click
            && !node.behave.disabled
            && node
                .style
                .fill
                .as_ref()
                .and_then(|f| f.pressed)
                .is_some_and(|c| node.style.fill.as_ref().is_some_and(|f| c != f.normal));
        item.dim = if node.overlay.is_some_and(|o| o.modal) || node.behave.modal {
            laid.modal_top = Some(index);
            Some(state.overlay_dim.get(&node.key).copied().unwrap_or(Color {
                r: 0,
                g: 0,
                b: 0,
                a: 160,
            }))
        } else {
            None
        };
        item.paint_hash = paint_hash(item, node);
    }
    if let Some(index) = state
        .overlays
        .iter()
        .rev()
        .filter_map(|key| laid.index.get(key).copied())
        .find(|&i| laid.items[i].dim.is_some())
    {
        laid.modal_top = Some(index);
    }
    for (index, item) in laid.items.iter().enumerate() {
        if item.culled || item.kind_tag == KindTag::ScrollTrack {
            continue;
        }
        let rect = visible(item);
        if area(rect) == 0 {
            continue;
        }
        let first = rect.y.div_euclid(32);
        let last = rect.bottom().saturating_sub(1).div_euclid(32);
        if i64::from(last) - i64::from(first) > 8192 {
            laid.hit_global.push(index);
        } else {
            for bin in first..=last {
                laid.hit_bins.entry(bin).or_default().push(index);
            }
        }
    }
    // The hover is what lies under the pointer in this layout, not in the last one the pointer moved over: a node that came
    // under a still pointer (a toast, a menu, the row a wheel step brought, a button of a rebuilt bar) is lit at once.
    laid.hover = crate::input::hover_in(laid, state);
    if laid.hover != state.hover {
        for key in [state.hover, laid.hover].into_iter().flatten() {
            let Some(index) = laid.index.get(&key).copied() else { continue };
            let Some(node) = node_at(root, &laid.items[index].node) else { continue };
            let item = &mut laid.items[index];
            if matches!(item.kind_tag, KindTag::ScrollTrack | KindTag::ScrollThumb) {
                continue;
            }
            item.fill = chosen_fill(node, state, laid.hover);
            item.paint_hash = paint_hash(item, node);
        }
    }
}

/// What the item draws, as one number: a layout that keeps it keeps the item's pixels (`diff`).
fn paint_hash(item: &Item, node: &Node) -> u64 {
    let mut hasher = DefaultHasher::new();
    (item.kind_tag as u8).hash(&mut hasher);
    item.fill.map(|c| [c.r, c.g, c.b, c.a]).hash(&mut hasher);
    node.style.radius.to_bits().hash(&mut hasher);
    node.style.opacity.to_bits().hash(&mut hasher);
    item.round_clip.map(f32::to_bits).hash(&mut hasher);
    (item.clip.x, item.clip.y, item.clip.w, item.clip.h).hash(&mut hasher);
    item.dim.map(|c| [c.r, c.g, c.b, c.a]).hash(&mut hasher);
    if let Some(Ring { stroke, outset }) = item.ring {
        [stroke.color.r, stroke.color.g, stroke.color.b, stroke.color.a].hash(&mut hasher);
        stroke.width.to_bits().hash(&mut hasher);
        outset.hash(&mut hasher);
    }
    if let Some(stroke) = node.style.stroke {
        [stroke.color.r, stroke.color.g, stroke.color.b, stroke.color.a].hash(&mut hasher);
        stroke.width.to_bits().hash(&mut hasher);
    }
    if let Some(line) = node.style.underline {
        [line.color.r, line.color.g, line.color.b, line.color.a].hash(&mut hasher);
        line.width.to_bits().hash(&mut hasher);
    }
    // The leaf's Debug representation covers nested text spans and image sources.
    match &node.kind {
        Kind::Leaf(Leaf::Anim(spec)) => {
            spec.asset.hash(&mut hasher);
            spec.running.hash(&mut hasher);
        }
        Kind::Leaf(Leaf::Term(spec)) => spec.id.hash(&mut hasher),
        Kind::Leaf(leaf) => format!("{leaf:?}").hash(&mut hasher),
        _ => {}
    }
    hasher.finish()
}

fn visible(item: &Item) -> RectPx {
    item.rect.intersect(item.clip)
}
/// What the item draws: its visible box, and the ring of its focus when that stands out of its edge (with the line's
/// width, which the canvas centres on the ring's rectangle).
fn drawn(item: &Item) -> RectPx {
    match item.ring {
        Some(Ring { stroke, outset }) if outset > 0 => {
            let d = outset + stroke.width.ceil() as i32;
            RectPx { x: item.rect.x - d, y: item.rect.y - d, w: item.rect.w + 2 * d, h: item.rect.h + 2 * d }.intersect(item.clip)
        }
        _ => visible(item),
    }
}
fn area(r: RectPx) -> i64 {
    i64::from(r.w.max(0)) * i64::from(r.h.max(0))
}
fn union(a: RectPx, b: RectPx) -> RectPx {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    RectPx {
        x,
        y,
        w: a.right().max(b.right()).saturating_sub(x),
        h: a.bottom().max(b.bottom()).saturating_sub(y),
    }
}
fn touches(a: RectPx, b: RectPx) -> bool {
    a.x <= b.right() && b.x <= a.right() && a.y <= b.bottom() && b.y <= a.bottom()
}
fn merge(rects: &mut Vec<RectPx>) {
    loop {
        let mut changed = false;
        'scan: for i in 0..rects.len() {
            for j in i + 1..rects.len() {
                let box_rect = union(rects[i], rects[j]);
                if touches(rects[i], rects[j])
                    && area(box_rect) * 4 <= (area(rects[i]) + area(rects[j])) * 5
                {
                    rects[i] = box_rect;
                    rects.swap_remove(j);
                    changed = true;
                    break 'scan;
                }
            }
        }
        if !changed {
            break;
        }
    }
    while rects.len() > 16 {
        let mut best = (0, 1, i64::MAX);
        for i in 0..rects.len() {
            for j in i + 1..rects.len() {
                let cost = area(union(rects[i], rects[j])) - area(rects[i]) - area(rects[j]);
                if cost < best.2 {
                    best = (i, j, cost);
                }
            }
        }
        rects[best.0] = union(rects[best.0], rects[best.1]);
        rects.swap_remove(best.1);
    }
    rects.sort_by_key(|r| (r.y, r.x));
}

pub fn diff(old: &Laid, new: &Laid) -> Vec<RectPx> {
    let mut rects = Vec::new();
    let old_modal = old.modal_top.map(|i| &old.items[i]);
    let new_modal = new.modal_top.map(|i| &new.items[i]);
    if old_modal.map(|i| (i.key, i.dim)) != new_modal.map(|i| (i.key, i.dim)) {
        if let Some(root) = old.items.first().or_else(|| new.items.first()) {
            rects.push(root.rect);
        }
    }
    for item in &old.items {
        let other = new.get(item.key);
        if other.is_none_or(|b| {
            b.rect != item.rect
                || b.inner != item.inner
                || b.clip != item.clip
                || b.paint_hash != item.paint_hash
        }) {
            let r = drawn(item);
            if area(r) > 0 {
                rects.push(r);
            }
            if let Some(b) = other {
                let r = drawn(b);
                if area(r) > 0 {
                    rects.push(r);
                }
            }
        }
    }
    for item in &new.items {
        if !old.index.contains_key(&item.key) {
            let r = visible(item);
            if area(r) > 0 {
                rects.push(r);
            }
        }
    }
    merge(&mut rects);
    rects
}

/// A scroll whose offset alone changed between two layouts: the pixels already drawn in `region` (its viewport as seen)
/// move by `dy` (down when positive) in the window's picture, and only what that does not cover is drawn again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shift {
    pub region: RectPx,
    pub dy: i32,
}

/// `diff` for a new layout in which a scroll may only have moved its content: the scroll whose content moved by the
/// change of its offset (same viewport, same ancestors) gives a `Shift`, and the rectangles are then what the shifted
/// pixels do not make right — the strip the move uncovers, every item over the viewport that does not move with the
/// content (a bar, an overlay: where it was, where its pixels were carried, where it is), and every item that changed
/// besides the move. Without such a scroll it is `diff`. One scroll per layout: of two, the larger is shifted.
pub fn diff_scrolled(old: &Laid, new: &Laid) -> (Vec<RectPx>, Option<Shift>) {
    let Some((scroll, shift)) = scroll_shift(old, new) else { return (diff(old, new), None) };
    let region = shift.region;
    let moved = |r: RectPx| RectPx { y: r.y + shift.dy, ..r };
    let shifted = moved(region).intersect(region);
    let mut rects = Vec::new();
    // The strip the move uncovers (the viewport less where its old pixels landed).
    if shift.dy > 0 {
        rects.push(RectPx { h: shifted.y - region.y, ..region });
    } else {
        rects.push(RectPx { y: shifted.bottom(), h: region.bottom() - shifted.bottom(), ..region });
    }
    let ancestors = |laid: &Laid, from: usize| {
        let mut chain = Vec::new();
        let mut at = Some(from);
        while let Some(i) = at { chain.push(laid.items[i].key); at = laid.items[i].parent; }
        chain
    };
    let keep: Vec<Key> = ancestors(new, scroll);
    // The viewport's part left out of the region (the bar's column): the content under it moved too, so it is drawn when a
    // moving item reaches into it.
    let viewport = new.items[scroll].inner.intersect(new.items[scroll].clip);
    let column = RectPx { x: region.right(), w: viewport.right() - region.right(), ..region };
    let mut under_column = false;
    let inside = |laid: &Laid, index: usize| {
        let mut at = laid.items[index].parent;
        while let Some(i) = at {
            if laid.items[i].key == new.items[scroll].key { return true; }
            at = laid.items[i].parent;
        }
        false
    };
    for (index, item) in old.items.iter().enumerate() {
        if keep.contains(&item.key) { continue; }
        let other = new.index.get(&item.key).map(|&i| (i, &new.items[i]));
        let changed = other.is_none_or(|(_, b)| b.rect != item.rect || b.inner != item.inner || b.clip != item.clip || b.paint_hash != item.paint_hash);
        let rides = !matches!(item.kind_tag, KindTag::ScrollTrack | KindTag::ScrollThumb)
            && inside(old, index)
            && other.is_some_and(|(i, b)| inside(new, i) && b.rect == moved(item.rect) && b.inner == moved(item.inner) && b.clip == item.clip && b.paint_hash == item.paint_hash);
        if rides {
            under_column |= area(visible(item).intersect(column)) > 0 || other.is_some_and(|(_, b)| area(visible(b).intersect(column)) > 0);
            continue;
        }
        // A box of the content that grew or moved with its ends outside the viewport (the column of a list that lays out
        // only its part in view): in the viewport it paints the same pixels in every row, which the shift keeps. A filled
        // box keeps its rounded corners 32 px away.
        let margin = if item.fill.is_some() { 32 } else { 0 };
        let spans = |r: RectPx| r.y + margin <= region.y && r.bottom() >= region.bottom() + margin;
        let spanning = matches!(item.kind_tag, KindTag::Row | KindTag::Col | KindTag::Stack)
            && inside(old, index)
            && spans(item.rect)
            && other.is_some_and(|(i, b)| inside(new, i) && spans(b.rect) && b.rect.x == item.rect.x && b.rect.w == item.rect.w && b.clip == item.clip && b.fill == item.fill && b.paint_hash == item.paint_hash);
        if spanning { continue; }
        let seen = visible(item);
        if !changed && area(seen.intersect(region)) == 0 { continue; }
        for r in [seen, moved(seen).intersect(region)] {
            if area(r) > 0 { rects.push(r); }
        }
        if let Some((_, b)) = other {
            let r = visible(b);
            if area(r) > 0 { rects.push(r); }
        }
    }
    for item in &new.items {
        if !old.index.contains_key(&item.key) {
            let r = visible(item);
            if area(r) > 0 { rects.push(r); }
        }
    }
    if under_column && area(column) > 0 { rects.push(column); }
    merge(&mut rects);
    (rects, Some(shift))
}

/// Whether item `index` of `laid` lies inside item `scroll`.
fn below(laid: &Laid, index: usize, scroll: usize) -> bool {
    let mut at = laid.items[index].parent;
    while let Some(i) = at {
        if i == scroll { return true; }
        at = laid.items[i].parent;
    }
    false
}

/// The scroll of `new` (its index) that only moved its content since `old`, and that move: same key, rectangles and clip,
/// unchanged ancestors without a rounded clip, a vertical move of its content smaller than its viewport.
fn scroll_shift(old: &Laid, new: &Laid) -> Option<(usize, Shift)> {
    if old.modal_top.map(|i| (old.items[i].key, old.items[i].dim)) != new.modal_top.map(|i| (new.items[i].key, new.items[i].dim)) {
        return None;
    }
    // How far the scroll's content moved: the move most of its seen area made (a list that lays out only the part in view
    // moves its spacers, not its laid items, when the part changes).
    let moved_by = |was: usize, index: usize, region: RectPx| {
        let mut votes: Vec<(i32, i64)> = Vec::new();
        for (i, b) in new.items.iter().enumerate().skip(index + 1) {
            if matches!(b.kind_tag, KindTag::ScrollTrack | KindTag::ScrollThumb) || !below(new, i, index) { continue; }
            let Some(&j) = old.index.get(&b.key) else { continue };
            let a = &old.items[j];
            if !below(old, j, was) || a.rect.x != b.rect.x || a.rect.w != b.rect.w || a.rect.h != b.rect.h || a.paint_hash != b.paint_hash { continue; }
            let weight = area(visible(b).intersect(region));
            if weight == 0 { continue; }
            let dy = b.rect.y - a.rect.y;
            match votes.iter_mut().find(|v| v.0 == dy) { Some(v) => v.1 += weight, None => votes.push((dy, weight)) }
        }
        votes.into_iter().max_by_key(|v| v.1).map(|v| v.0)
    };
    let mut best: Option<(usize, Shift)> = None;
    for (index, item) in new.items.iter().enumerate() {
        if item.kind_tag != KindTag::Scroll { continue; }
        let Some(&was) = old.index.get(&item.key) else { continue };
        let before = &old.items[was];
        if before.rect != item.rect || before.inner != item.inner || before.clip != item.clip || before.round_clip.is_some() {
            continue;
        }
        let mut region = item.inner.intersect(item.clip);
        // The bar's column at the right edge does not move with the content: it is left out of the region (its track spans
        // the viewport's height, and marked over the region it would join the uncovered strip into the whole viewport).
        if let Some(track) = new.items.iter().skip(index + 1).find(|i| i.parent == Some(index) && i.kind_tag == KindTag::ScrollTrack) {
            if track.rect.x > region.x && track.rect.x < region.right() { region.w = track.rect.x - region.x; }
        }
        if area(region) == 0 { continue; }
        let Some(dy) = moved_by(was, index, region) else { continue };
        if dy == 0 || dy.abs() >= region.h { continue; }
        // The ancestors' pixels under the viewport must not change: same place and paint, no rounded clip.
        let mut at = item.parent;
        let mut steady = true;
        while let Some(i) = at {
            let up = &new.items[i];
            steady &= up.round_clip.is_none() && old.get(up.key).is_some_and(|o| o.rect == up.rect && o.clip == up.clip && o.paint_hash == up.paint_hash);
            at = up.parent;
        }
        if steady && best.is_none_or(|(_, s)| area(s.region) < area(region)) {
            best = Some((index, Shift { region, dy }));
        }
    }
    best
}

/// The running animations with any part on the screen: each with its whole laid rectangle — the film is drawn at its
/// own size and the clip of the scrolling list cuts it (the painter's `anim` draws under the item's clip), so a dot half
/// under the list's edge stays round and is cut straight, not squeezed into the visible strip.
pub fn anim_rects(laid: &Laid) -> Vec<(Key, AssetId, RectPx, u16)> {
    laid.items
        .iter()
        .filter_map(|item| {
            if item.kind_tag != KindTag::Anim || item.culled || area(visible(item)) == 0 {
                return None;
            }
            // Animation metadata is retained in the laid item by resolve.
            item.anim
                .filter(|spec| spec.running)
                .map(|spec| (item.key, spec.asset, item.rect, spec.fps))
        })
        .collect()
}

pub fn paint(laid: &Laid, root: &Node, damage: &[RectPx], painter: &mut dyn Painter) {
    for &dirty in damage {
        if area(dirty) == 0 {
            continue;
        }
        painter.push_clip(dirty, None);
        // A damage the terminal covers whole is drawn from the terminal on: what lies under it (the window's ground) would
        // be filled only to be copied over. A terminal's every frame was drawn twice so (`fill_rows` as long as `copy_block`).
        let first = laid.items.iter().rposition(|item| covers(laid, item, dirty)).unwrap_or(0);
        for item in &laid.items[first..] {
            if let Some(color) = item.dim {
                painter.fill(dirty, color, 0.0, 1.0);
            }
            // A bar draws what `bars_frame` gave its node, which may reach past its items (a slider still thin-ing out).
            let bar = matches!(item.kind_tag, KindTag::ScrollTrack | KindTag::ScrollThumb)
                .then(|| item.parent.and_then(|p| laid.bars.get(&laid.items[p].key)))
                .map(|b| b.copied());
            let seen = match bar {
                Some(Some(b)) => b.area().intersect(item.clip).intersect(dirty),
                Some(None) => continue,
                None => drawn(item).intersect(dirty),
            };
            if area(seen) == 0 {
                continue;
            }
            let mut clips = 0;
            let mut ancestor = item.parent;
            while let Some(index) = ancestor {
                let parent = &laid.items[index];
                if let Some(round) = parent.round_clip {
                    painter.push_clip(parent.rect.intersect(parent.clip), Some(round));
                    clips += 1;
                }
                ancestor = parent.parent;
            }
            painter.push_clip(item.clip, item.round_clip);
            clips += 1;
            let mut opacity = item.opacity;
            let mut parent = item.parent;
            while let Some(index) = parent {
                opacity *= laid.items[index].opacity;
                parent = laid.items[index].parent;
            }
            if let Some(color) = item.fill {
                painter.fill(
                    item.rect,
                    color,
                    node_at(root, &item.node).map_or(0.0, |n| n.style.radius),
                    opacity,
                );
            }
            if let Some(Some(b)) = bar {
                if item.kind_tag == KindTag::ScrollTrack {
                    if b.trough_color.a > 0 {
                        painter.fill(b.trough, b.trough_color, b.radius, opacity * b.opacity);
                    }
                } else {
                    let ring = RectPx { x: b.slider.x - 1, y: b.slider.y - 1, w: b.slider.w + 2, h: b.slider.h + 2 };
                    painter.stroke(ring, &Stroke { color: b.outline, width: 1.0 }, b.radius + 1.0, opacity * b.opacity);
                    painter.fill(b.slider, b.slider_color, b.radius, opacity * b.opacity);
                }
            } else if !matches!(item.kind_tag, KindTag::ScrollTrack | KindTag::ScrollThumb) {
                if let Some(node) = node_at(root, &item.node) {
                    if let Some(stroke) = &node.style.stroke {
                        painter.stroke(item.rect, stroke, node.style.radius, opacity);
                    }
                    // The shown focus: at the node's edge with its rounding, as libadwaita's outline at an offset of
                    // minus its width.
                    if let Some(Ring { stroke, outset }) = &item.ring {
                        let (r, o) = (item.rect, *outset);
                        let around = RectPx { x: r.x - o, y: r.y - o, w: r.w + 2 * o, h: r.h + 2 * o };
                        painter.stroke(around, stroke, node.style.radius + if o > 0 { o as f32 } else { 0.0 }, opacity);
                    }
                    if let Some(line) = &node.style.underline {
                        painter.underline(item.rect, line, opacity);
                    }
                    // A text or a picture sits in the content box (inside the padding); a text is cut at the
                    // node's own edge, as CSS cuts an overflow at the padding box.
                    match &node.kind {
                        Kind::Leaf(Leaf::Text(spec)) => {
                            painter.push_clip(item.rect, None);
                            painter.text(item.inner, spec, opacity);
                            painter.pop_clip();
                        }
                        Kind::Leaf(Leaf::Image(spec)) => painter.image(item.inner, spec, opacity),
                        Kind::Leaf(Leaf::Anim(spec)) => painter.anim(item.rect, spec, item.key, opacity),
                        Kind::Leaf(Leaf::Term(spec)) => painter.term(item.rect, spec, seen),
                        _ => {}
                    }
                }
            }
            for _ in 0..clips {
                painter.pop_clip();
            }
        }
        painter.pop_clip();
    }
}
