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
    fn term(&mut self, rect: RectPx, spec: &TermSpec, damage: RectPx);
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
            let r = visible(item);
            if area(r) > 0 {
                rects.push(r);
            }
            if let Some(b) = other {
                let r = visible(b);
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
        for item in &laid.items {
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
                None => visible(item).intersect(dirty),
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
