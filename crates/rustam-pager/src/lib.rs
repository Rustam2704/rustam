//! The data for showing a very long text made of paragraphs (the transcript reader).
//!
//! No drawing and no Wayland. The crate keeps the paragraphs, the remembered heights and
//! the found hits, and answers the question "what is visible now" with a list of
//! paragraphs with their places. Places are computed by a sum tree (Fenwick): a place query and
//! a change of one height take O(log n). No threads, no clocks, no timers.

mod fenwick;
mod search;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;

use fenwick::Fenwick;
use search::{Needle, Scratch};

/// A paragraph. `id` is stable between reloads of the list. `text` is shared: a list made again (another filter of the
/// same paragraphs) takes the texts it had, not copies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: u64,
    pub kind: u8,
    pub text: Arc<str>,
}

/// The place of a paragraph: `y` is from the start of the whole text, in points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    pub index: usize,
    pub y: i64,
    pub height: i32,
}

/// The answer to "what to show".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub items: Vec<Placed>,
    pub offset: i64,
    pub total: i64,
}

/// A hit: byte bounds in `Item.text`, on character boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub item: usize,
    pub start: usize,
    pub end: usize,
}

/// The place of reading that outlives forgotten heights, settled by the next `window`.
#[derive(Debug, Clone, Copy)]
enum Keep {
    /// The paragraph at the top and how far into it the top of the view was, as `inner` of the `height` the paragraph had. The
    /// next `window` measures that paragraph first and puts the view at the same fraction of its new height (a place inside a tall
    /// paragraph cannot be kept in px: the paragraph has the estimate until measured).
    At { index: usize, inner: i64, height: i64 },
    /// The end of the text: the next `window` measures what it shows and puts the last line at the bottom of the view. Said
    /// outright, since an offset from the estimates cannot say it (a few tall paragraphs are estimated shorter than the view, and
    /// their estimated end is the start).
    End,
    /// The paragraph at the top after a new list (`set_items`) and how far into it, in px, the top of the view was. The next
    /// `window` measures it first and puts the view as far into it again, before it clamps: a paragraph whose text changed
    /// (a folded message unfolded) has the estimate until then, and a view clamped to that estimate jumped to the start.
    Into { index: usize, inner: i64 },
}

pub struct Pager {
    items: Vec<Item>,
    /// Set by `forget_heights`, settled by the next `window`; any other placing of the view takes it away.
    keep: Option<Keep>,
    /// The remembered heights at the current width; `None` means not measured.
    heights: Vec<Option<i32>>,
    /// The slots `height (or estimate) + gap` per paragraph.
    fen: Fenwick,
    width: i32,
    estimate: i32,
    gap: i32,
    offset: i64,
    /// The last known height of the viewport (0 means unknown).
    viewport: i32,
    query: String,
    case_sensitive: bool,
    hits: Vec<Hit>,
    current: Option<usize>,
}

impl Pager {
    /// `estimate` is the height of an unmeasured paragraph, `gap` is the gap between paragraphs.
    /// The width is 0 until `set_width`.
    pub fn new(estimate: i32, gap: i32) -> Self {
        Self {
            items: Vec::new(),
            keep: None,
            heights: Vec::new(),
            fen: Fenwick::new(),
            width: 0,
            estimate: estimate.max(0),
            gap: gap.max(0),
            offset: 0,
            viewport: 0,
            query: String::new(),
            case_sensitive: false,
            hits: Vec::new(),
            current: None,
        }
    }

    fn slot(&self, height: Option<i32>) -> i64 {
        i64::from(height.unwrap_or(self.estimate).max(0)) + i64::from(self.gap)
    }

    fn rebuild_fen(&mut self) {
        let values: Vec<i64> = self.heights.iter().map(|h| self.slot(*h)).collect();
        self.fen = Fenwick::from_values(&values);
    }

    fn height_of(&self, index: usize) -> i32 {
        self.heights[index].unwrap_or(self.estimate).max(0)
    }

    /// Where a point `inner` px into the slot of a paragraph `was` px high falls in its slot at the height `height`: inside the
    /// text at the same fraction of it, inside the gap after the text as far into the gap. A view whose top stood in the gap
    /// under a short paragraph was clamped to the end of the text, and the text jumped down by what of the gap was above.
    fn place_in_slot(&self, inner: i64, was: i64, height: i64) -> i64 {
        if inner < was { inner * height / was } else { height + (inner - was).min(i64::from(self.gap)) }
    }

    /// Remembers a height, returns the change of the slot.
    fn set_height(&mut self, index: usize, height: i32) -> i64 {
        let height = height.max(0);
        let delta = self.slot(Some(height)) - self.slot(self.heights[index]);
        self.heights[index] = Some(height);
        self.fen.add(index, delta);
        delta
    }

    /// The top of a paragraph from the start of the text.
    pub fn y_of(&self, index: usize) -> i64 {
        self.fen.prefix(index)
    }

    /// The paragraph whose slot holds the point `y` (past the end, the last one).
    pub fn index_at(&self, y: i64) -> Option<usize> {
        let n = self.items.len();
        if n == 0 {
            return None;
        }
        Some(self.fen.find(y.max(0)).min(n - 1))
    }

    /// The first visible paragraph and its place on the screen (`y - offset`, at most zero).
    fn anchor(&self) -> Option<(usize, i64)> {
        let index = self.index_at(self.offset)?;
        Some((index, self.y_of(index) - self.offset))
    }

    fn max_offset(&self, viewport: i32) -> i64 {
        (self.total() - i64::from(viewport.max(0))).max(0)
    }

    fn clamp_offset(&mut self, viewport: i32) {
        let max = self.max_offset(viewport);
        self.offset = self.offset.clamp(0, max);
    }

    /// The paragraphs crossing `[lo, hi)`, with their current (possibly estimated) heights.
    fn placed_range(&self, lo: i64, hi: i64) -> Vec<Placed> {
        let Some(first) = self.index_at(lo) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut y = self.y_of(first);
        for index in first..self.items.len() {
            if y >= hi {
                break;
            }
            let height = self.height_of(index);
            if y + i64::from(height) > lo || y >= lo {
                out.push(Placed { index, y, height });
            }
            y += i64::from(height) + i64::from(self.gap);
        }
        out
    }

    /// A new list. The heights of paragraphs with the same id and the same text are kept;
    /// the first visible paragraph (by id) stays at the same place on the screen, and if it
    /// is gone, the nearest following survivor does.
    pub fn set_items(&mut self, items: Vec<Item>) {
        let new_index: HashMap<u64, usize> =
            items.iter().enumerate().map(|(i, it)| (it.id, i)).collect();
        let old_index: HashMap<u64, usize> = self
            .items
            .iter()
            .enumerate()
            .map(|(i, it)| (it.id, i))
            .collect();

        let mut placement = None;
        if let Some((anchor, _)) = self.anchor() {
            for old in anchor..self.items.len() {
                if let Some(&now) = new_index.get(&self.items[old].id) {
                    placement = Some((now, self.y_of(old) - self.offset));
                    break;
                }
            }
        }

        // A place waiting for its paragraph to be measured goes to that paragraph's new index (the next survivor, from its top).
        let keep = self.keep.and_then(|k| match k {
            Keep::End => Some(Keep::End),
            Keep::At { index, inner, height } => (index..self.items.len()).find_map(|old| {
                let now = *new_index.get(&self.items[old].id)?;
                Some(if old == index { Keep::At { index: now, inner, height } } else { Keep::At { index: now, inner: 0, height: 1 } })
            }),
            Keep::Into { index, inner } => (index..self.items.len()).find_map(|old| {
                let now = *new_index.get(&self.items[old].id)?;
                Some(Keep::Into { index: now, inner: if old == index { inner } else { 0 } })
            }),
        });
        // Without a place kept already, the first paragraph in the view is the one kept.
        let keep = keep.or_else(|| placement.map(|(now, screen)| Keep::Into { index: now, inner: -screen }));
        let heights: Vec<Option<i32>> = items
            .iter()
            .map(|it| {
                let old = *old_index.get(&it.id)?;
                (self.items[old].text == it.text)
                    .then(|| self.heights[old])
                    .flatten()
            })
            .collect();
        self.items = items;
        self.heights = heights;
        self.keep = keep;
        self.rebuild_fen();

        self.offset = match placement {
            Some((now, screen)) => self.y_of(now) - screen,
            None => 0,
        };
        self.offset = self.offset.clamp(0, self.max_offset(self.viewport));
        self.recompute_hits();
        self.current = None;
    }

    /// Appends to the end. If the offset was at the very bottom, it stays at the bottom.
    /// The "bottom" is known from the last `window`/`scroll_by`/`scroll_to_end`.
    pub fn append(&mut self, items: Vec<Item>) {
        let stick = self.viewport > 0 && self.at_end(self.viewport);
        let from = self.items.len();
        for item in items {
            self.heights.push(None);
            let slot = self.slot(None);
            self.fen.push(slot);
            self.items.push(item);
        }
        if stick {
            // The new paragraphs are only estimated: the next `window` puts the view at their measured end (a view that
            // stood at 0 over a short text, too).
            self.offset = self.max_offset(self.viewport);
            self.keep = Some(Keep::End);
        }
        self.find_in(from);
    }

    /// Another width: the heights are forgotten, the first visible paragraph stays in place.
    pub fn set_width(&mut self, width: i32) {
        if width == self.width {
            return;
        }
        self.width = width;
        self.forget_heights();
    }

    /// The measurements are stale at the same width (another font size): the heights are forgotten. The place of reading stays:
    /// at the end, the end; else the first visible paragraph with the same fraction of it above the view (kept until the next
    /// `window` has measured that paragraph, so a view deep inside a tall paragraph does not run on through the estimates).
    pub fn forget_heights(&mut self) {
        // Forgotten twice before a `window` (a width and a font size): the place of the first one is the one to keep (a place
        // still kept is not the end, however short the estimated text is).
        // A place kept in px (a new list) is kept as a fraction: every height is measured again.
        let kept = match self.keep {
            Some(Keep::Into { index, inner }) if index < self.items.len() => Some(Keep::At { index, inner, height: i64::from(self.height_of(index)).max(1) }),
            other => other,
        };
        let keep = kept.or_else(|| {
            let index = self.index_at(self.offset)?;
            if self.viewport > 0 && self.at_end(self.viewport) {
                return Some(Keep::End);
            }
            Some(Keep::At { index, inner: self.offset - self.y_of(index), height: i64::from(self.height_of(index)).max(1) })
        });
        self.heights.fill(None);
        self.rebuild_fen();
        self.keep = keep;
        match keep {
            Some(Keep::End) => self.offset = self.max_offset(self.viewport),
            // Until measured the paragraph has the estimate: the view is put in it at the same fraction of that.
            Some(Keep::At { index, inner, height }) => {
                self.offset = self.y_of(index) + self.place_in_slot(inner, height, i64::from(self.estimate));
            }
            Some(Keep::Into { .. }) | None => {}
        }
    }

    /// Another estimate and gap (the same text at another scale): the heights are forgotten,
    /// the first visible paragraph stays where it is on the screen, and the search with its
    /// current hit stays.
    pub fn set_metrics(&mut self, estimate: i32, gap: i32) {
        self.estimate = estimate.max(0);
        self.gap = gap.max(0);
        self.forget_heights();
    }

    /// A height known later than the paragraph was placed (it was laid out off the window's thread and had an estimate until
    /// then) replaces the one it has. The text in the view does not move: the first paragraph whose top is in the view stays
    /// where it is on the screen, so a paragraph that starts above the view grows or shrinks upwards (its end and what follows
    /// stay), one that starts in the view or below it downwards.
    pub fn refine(&mut self, index: usize, height: i32) {
        if index >= self.items.len() {
            return;
        }
        let above = self.y_of(index) < self.offset;
        let delta = self.set_height(index, height);
        // A kept place is settled by the next `window` from the heights as they are then.
        if self.keep.is_some() {
            return;
        }
        if above {
            self.offset += delta;
        }
        if self.viewport > 0 {
            self.clamp_offset(self.viewport);
        }
    }

    /// The first visible paragraph and its place on the screen (`y - offset`, at most zero).
    pub fn first_visible(&self) -> Option<(usize, i64)> {
        self.anchor()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn item(&self, index: usize) -> &Item {
        &self.items[index]
    }

    /// The measured heights plus the estimate for the unmeasured ones plus the gaps.
    pub fn total(&self) -> i64 {
        if self.items.is_empty() {
            return 0;
        }
        self.fen.prefix(self.items.len()) - i64::from(self.gap)
    }

    pub fn offset(&self) -> i64 {
        self.offset
    }

    /// The offset is clamped to `[0, total - viewport]`.
    pub fn scroll_by(&mut self, dy: i64, viewport: i32) {
        self.viewport = viewport;
        self.keep = None;
        self.offset = self.offset.saturating_add(dy);
        self.clamp_offset(viewport);
    }

    /// The view goes to the end, and the next `window` keeps it at the end of what it measures: the end placed now is
    /// the one of the estimates, which a text shorter than the view by its estimates (offset 0) would otherwise keep.
    pub fn scroll_to_end(&mut self, viewport: i32) {
        self.viewport = viewport;
        self.keep = Some(Keep::End);
        self.offset = self.max_offset(viewport);
    }

    pub fn at_end(&self, viewport: i32) -> bool {
        self.offset >= self.total() - i64::from(viewport.max(0))
    }

    /// What to show: the paragraphs crossing `[offset - margin, offset + viewport + margin)`.
    /// The unmeasured ones among them are measured through `measure(item, width)` and remembered.
    /// Refined heights above the first visible paragraph shift the offset by the same
    /// amount, and at the very bottom the offset stays at the bottom: the visible text does not jump.
    pub fn window(
        &mut self,
        viewport: i32,
        margin: i32,
        measure: &mut dyn FnMut(&Item, i32) -> i32,
    ) -> Window {
        // A view standing at the end stays at the end when the viewport changes (the box below the text grew or shrank): the end is
        // judged by the viewport it was placed in, since the same offset in a lower view no longer reaches the end.
        let ended = self.keep.is_none() && self.viewport > 0 && viewport != self.viewport && self.at_end(self.viewport);
        if ended {
            self.keep = Some(Keep::End);
        }
        self.viewport = viewport;
        let view = i64::from(viewport.max(0));
        let margin = i64::from(margin.max(0));
        // A kept place: its paragraph is measured first, the view goes to the same fraction of it. The estimates of the paragraphs
        // below it say nothing yet about where the end is: the first pass neither clamps nor counts the view as standing at the end.
        // A kept end: every pass of the measuring puts the view at the end of what is known by then, so the end it stops at is the
        // measured one, even when the estimated end was the start.
        let mut settling = false;
        let mut to_end = false;
        match self.keep.take() {
            Some(Keep::At { index, inner, height: was }) if index < self.items.len() => {
                if self.heights[index].is_none() {
                    let height = measure(&self.items[index], self.width);
                    self.set_height(index, height);
                }
                let height = i64::from(self.height_of(index));
                self.offset = self.y_of(index) + self.place_in_slot(inner, was, height);
                settling = true;
            }
            Some(Keep::End) => {
                self.offset = self.max_offset(viewport);
                to_end = true;
            }
            Some(Keep::Into { index, inner }) if index < self.items.len() => {
                if self.heights[index].is_none() {
                    let height = measure(&self.items[index], self.width);
                    self.set_height(index, height);
                }
                // The place is kept in px within the paragraph's slot, the gap after its text included.
                self.offset = self.y_of(index) + inner.min(i64::from(self.height_of(index)) + i64::from(self.gap));
                settling = true;
            }
            Some(Keep::At { .. } | Keep::Into { .. }) | None => {}
        }
        loop {
            if !settling {
                self.clamp_offset(viewport);
            }
            let Some(anchor) = self.index_at(self.offset) else {
                self.offset = 0;
                break;
            };
            let pinned = to_end || (!settling && self.offset > 0 && self.offset >= self.total() - view);
            settling = false;
            let (lo, hi) = (self.offset - margin, self.offset + view + margin);
            let todo: Vec<usize> = self
                .placed_range(lo, hi)
                .into_iter()
                .map(|p| p.index)
                .filter(|&i| self.heights[i].is_none())
                .collect();
            if todo.is_empty() {
                break;
            }
            for index in todo {
                let height = measure(&self.items[index], self.width);
                let delta = self.set_height(index, height);
                if index < anchor {
                    self.offset += delta;
                }
            }
            if pinned {
                self.offset = self.max_offset(viewport);
            }
        }
        self.clamp_offset(viewport);
        let lo = self.offset - margin;
        let hi = self.offset + view + margin;
        Window {
            items: self.placed_range(lo, hi),
            offset: self.offset,
            total: self.total(),
        }
    }

    /// A search over the data. An empty query clears it. Case-insensitive search goes by
    /// the `to_lowercase` of characters. Returns the number of hits.
    pub fn search(&mut self, query: &str, case_sensitive: bool) -> usize {
        self.query = query.to_owned();
        self.case_sensitive = case_sensitive;
        self.recompute_hits();
        self.current = None;
        self.hits.len()
    }

    fn recompute_hits(&mut self) {
        self.hits.clear();
        self.find_in(0);
    }

    /// Appends the query's hits in the paragraphs starting from `from`.
    fn find_in(&mut self, from: usize) {
        if self.query.is_empty() {
            return;
        }
        let needle = Needle::new(&self.query, self.case_sensitive);
        let mut scratch = Scratch::default();
        for (index, item) in self.items.iter().enumerate().skip(from) {
            needle.find_all(&item.text, index, &mut scratch, &mut self.hits);
        }
    }

    pub fn hits(&self) -> &[Hit] {
        &self.hits
    }

    pub fn current_hit(&self) -> Option<usize> {
        self.current
    }

    /// The hit `index` becomes the current one, without a scroll (a search given back to a
    /// text read again). False when there is no such hit.
    pub fn set_current_hit(&mut self, index: usize) -> bool {
        if index >= self.hits.len() {
            return false;
        }
        self.current = Some(index);
        true
    }

    /// The next hit, wrapping around. While there is no current one, the first hit
    /// whose paragraph starts no higher than the current offset (otherwise the first).
    pub fn next_hit(&mut self) -> Option<&Hit> {
        let n = self.hits.len();
        if n == 0 {
            return None;
        }
        let index = match self.current {
            Some(c) => (c + 1) % n,
            None => {
                let above = self
                    .hits
                    .partition_point(|h| self.y_of(h.item) < self.offset);
                if above == n { 0 } else { above }
            }
        };
        self.current = Some(index);
        self.hits.get(index)
    }

    /// The previous hit, wrapping around. While there is no current one, the last
    /// hit above the current offset (otherwise the last).
    pub fn prev_hit(&mut self) -> Option<&Hit> {
        let n = self.hits.len();
        if n == 0 {
            return None;
        }
        let index = match self.current {
            Some(c) => (c + n - 1) % n,
            None => {
                let above = self
                    .hits
                    .partition_point(|h| self.y_of(h.item) < self.offset);
                if above == 0 { n - 1 } else { above - 1 }
            }
        };
        self.current = Some(index);
        self.hits.get(index)
    }

    /// Sets the offset so that the top of the hit's paragraph lies at a third of the screen;
    /// the paragraphs between the top of the screen and the hit are measured if they were not.
    /// The hit becomes the current one.
    pub fn reveal_hit(
        &mut self,
        hit: usize,
        viewport: i32,
        measure: &mut dyn FnMut(&Item, i32) -> i32,
    ) {
        let Some(found) = self.hits.get(hit).copied() else {
            return;
        };
        self.viewport = viewport;
        self.keep = None;
        self.current = Some(hit);
        let item = found.item;
        if self.heights[item].is_none() {
            let height = measure(&self.items[item], self.width);
            self.set_height(item, height);
        }
        loop {
            self.offset = self.y_of(item) - i64::from(viewport.max(0)) / 3;
            self.clamp_offset(viewport);
            let Some(top) = self.index_at(self.offset) else {
                break;
            };
            let todo: Vec<usize> = (top..=item)
                .filter(|&i| self.heights[i].is_none())
                .collect();
            if todo.is_empty() {
                break;
            }
            for index in todo {
                let height = measure(&self.items[index], self.width);
                self.set_height(index, height);
            }
        }
    }

    /// The hits of one paragraph (for highlighting the visible ones).
    pub fn hits_in(&self, item: usize) -> &[Hit] {
        let from = self.hits.partition_point(|h| h.item < item);
        let to = self.hits.partition_point(|h| h.item <= item);
        &self.hits[from..to]
    }
}
