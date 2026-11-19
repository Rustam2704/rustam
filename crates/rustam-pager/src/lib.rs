//! Данные для показа очень длинного текста из абзацев (читалка транскрипта).
//!
//! Без рисования и без Wayland. Крейт хранит абзацы, запомненные высоты и
//! найденные совпадения, а на вопрос «что сейчас видно» отвечает списком
//! абзацев с местами. Места считаются деревом сумм (Фенвика): запрос места и
//! смена одной высоты — за O(log n). Ни потоков, ни часов, ни таймеров.

mod fenwick;
mod search;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use fenwick::Fenwick;
use search::{Needle, Scratch};

/// Абзац. `id` устойчив между перезагрузками списка.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: u64,
    pub kind: u8,
    pub text: String,
}

/// Место абзаца: `y` — от начала всего текста, в точках.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    pub index: usize,
    pub y: i64,
    pub height: i32,
}

/// Ответ на «что показать».
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub items: Vec<Placed>,
    pub offset: i64,
    pub total: i64,
}

/// Совпадение: байтовые границы в `Item.text`, по границам знаков.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub item: usize,
    pub start: usize,
    pub end: usize,
}

pub struct Pager {
    items: Vec<Item>,
    /// Запомненные высоты на текущей ширине; `None` — не измерен.
    heights: Vec<Option<i32>>,
    /// Слоты `высота (или оценка) + зазор` по абзацам.
    fen: Fenwick,
    width: i32,
    estimate: i32,
    gap: i32,
    offset: i64,
    /// Последняя известная высота окна просмотра (0 — не известна).
    viewport: i32,
    query: String,
    case_sensitive: bool,
    hits: Vec<Hit>,
    current: Option<usize>,
}

impl Pager {
    /// `estimate` — высота неизмеренного абзаца, `gap` — зазор между абзацами.
    /// Ширина до `set_width` равна 0.
    pub fn new(estimate: i32, gap: i32) -> Self {
        Self {
            items: Vec::new(),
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

    /// Запоминает высоту, возвращает изменение слота.
    fn set_height(&mut self, index: usize, height: i32) -> i64 {
        let height = height.max(0);
        let delta = self.slot(Some(height)) - self.slot(self.heights[index]);
        self.heights[index] = Some(height);
        self.fen.add(index, delta);
        delta
    }

    /// Верх абзаца от начала текста.
    pub fn y_of(&self, index: usize) -> i64 {
        self.fen.prefix(index)
    }

    /// Абзац, в чьём слоте лежит точка `y` (за концом — последний).
    pub fn index_at(&self, y: i64) -> Option<usize> {
        let n = self.items.len();
        if n == 0 {
            return None;
        }
        Some(self.fen.find(y.max(0)).min(n - 1))
    }

    /// Первый видимый абзац и его место на экране (`y - offset`, не больше нуля).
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

    /// Абзацы, пересекающие `[lo, hi)`, с текущими (возможно оценочными) высотами.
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

    /// Новый список. Высоты абзацев с тем же id и тем же текстом сохраняются;
    /// первый видимый абзац (по id) остаётся на том же месте экрана, а если его
    /// больше нет — ближайший следующий уцелевший.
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
        self.rebuild_fen();

        self.offset = match placement {
            Some((now, screen)) => self.y_of(now) - screen,
            None => 0,
        };
        self.offset = self.offset.clamp(0, self.max_offset(self.viewport));
        self.recompute_hits();
        self.current = None;
    }

    /// Дописать в конец. Если смещение было у самого низа — остаётся у низа.
    /// «Низ» известен по последнему `window`/`scroll_by`/`scroll_to_end`.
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
            self.offset = self.max_offset(self.viewport);
        }
        self.find_in(from);
    }

    /// Другая ширина — высоты забываются, первый видимый абзац остаётся на месте.
    pub fn set_width(&mut self, width: i32) {
        if width == self.width {
            return;
        }
        self.width = width;
        self.forget_heights();
    }

    /// Измеренное устарело при той же ширине (другой размер шрифта) — высоты забываются,
    /// первый видимый абзац остаётся на месте.
    pub fn forget_heights(&mut self) {
        let anchor = self.anchor();
        self.heights.fill(None);
        self.rebuild_fen();
        if let Some((index, screen)) = anchor {
            self.offset = (self.y_of(index) - screen).max(0);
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

    /// Измеренные высоты плюс оценка для неизмеренных плюс зазоры.
    pub fn total(&self) -> i64 {
        if self.items.is_empty() {
            return 0;
        }
        self.fen.prefix(self.items.len()) - i64::from(self.gap)
    }

    pub fn offset(&self) -> i64 {
        self.offset
    }

    /// Смещение прижимается к `[0, total - viewport]`.
    pub fn scroll_by(&mut self, dy: i64, viewport: i32) {
        self.viewport = viewport;
        self.offset = self.offset.saturating_add(dy);
        self.clamp_offset(viewport);
    }

    pub fn scroll_to_end(&mut self, viewport: i32) {
        self.viewport = viewport;
        self.offset = self.max_offset(viewport);
    }

    pub fn at_end(&self, viewport: i32) -> bool {
        self.offset >= self.total() - i64::from(viewport.max(0))
    }

    /// Что показать: абзацы, пересекающие `[offset - margin, offset + viewport + margin)`.
    /// Неизмеренные среди них измеряются через `measure(item, width)` и запоминаются.
    /// Уточнение высот выше первого видимого абзаца сдвигает смещение на ту же
    /// величину, а у самого низа смещение остаётся у низа: видимый текст не прыгает.
    pub fn window(
        &mut self,
        viewport: i32,
        margin: i32,
        measure: &mut dyn FnMut(&Item, i32) -> i32,
    ) -> Window {
        self.viewport = viewport;
        let view = i64::from(viewport.max(0));
        let margin = i64::from(margin.max(0));
        loop {
            self.clamp_offset(viewport);
            let Some(anchor) = self.index_at(self.offset) else {
                self.offset = 0;
                break;
            };
            let pinned = self.offset > 0 && self.offset >= self.total() - view;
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
        let lo = self.offset - margin;
        let hi = self.offset + view + margin;
        Window {
            items: self.placed_range(lo, hi),
            offset: self.offset,
            total: self.total(),
        }
    }

    /// Поиск по данным. Пустой запрос очищает. Без учёта регистра — по
    /// `to_lowercase` знаков. Возвращает число совпадений.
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

    /// Дописывает совпадения запроса в абзацах начиная с `from`.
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

    /// Следующее совпадение по кругу. Пока текущего нет — первое совпадение,
    /// чей абзац начинается не выше текущего смещения (иначе первое).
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

    /// Предыдущее совпадение по кругу. Пока текущего нет — последнее
    /// совпадение выше текущего смещения (иначе последнее).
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

    /// Ставит смещение так, что верх абзаца совпадения лежит на трети экрана;
    /// абзацы между верхом экрана и совпадением измеряются, если не были.
    /// Совпадение становится текущим.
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

    /// Совпадения одного абзаца (для подсветки видимых).
    pub fn hits_in(&self, item: usize) -> &[Hit] {
        let from = self.hits.partition_point(|h| h.item < item);
        let to = self.hits.partition_point(|h| h.item <= item);
        &self.hits[from..to]
    }
}
