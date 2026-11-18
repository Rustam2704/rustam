//! Дерево Фенвика по длинам «слотов» абзацев: сумма префикса, смена одного
//! значения, дописывание и поиск по смещению — всё за O(log n).

#[derive(Debug, Default, Clone)]
pub(crate) struct Fenwick {
    /// 1-индексное дерево; `tree[0]` не используется.
    tree: Vec<i64>,
}

impl Fenwick {
    pub fn new() -> Self {
        Self { tree: vec![0] }
    }

    /// Построение за O(n).
    pub fn from_values(values: &[i64]) -> Self {
        let n = values.len();
        let mut tree = Vec::with_capacity(n + 1);
        tree.push(0);
        tree.extend_from_slice(values);
        for i in 1..=n {
            let j = i + i.isolate_lowest_one();
            if j <= n {
                let v = tree[i];
                tree[j] += v;
            }
        }
        Self { tree }
    }

    pub fn len(&self) -> usize {
        self.tree.len() - 1
    }

    /// Сумма первых `count` значений.
    pub fn prefix(&self, count: usize) -> i64 {
        let mut i = count.min(self.len());
        let mut sum = 0;
        while i > 0 {
            sum += self.tree[i];
            i -= i.isolate_lowest_one();
        }
        sum
    }

    /// Прибавить `delta` к значению с номером `index` (с нуля).
    pub fn add(&mut self, index: usize, delta: i64) {
        let n = self.len();
        let mut i = index + 1;
        while i <= n {
            self.tree[i] += delta;
            i += i.isolate_lowest_one();
        }
    }

    /// Дописать значение в конец.
    pub fn push(&mut self, value: i64) {
        let i = self.tree.len();
        let node = value + self.prefix(i - 1) - self.prefix(i - i.isolate_lowest_one());
        self.tree.push(node);
    }

    /// Сколько первых значений даёт сумму не больше `y` (значения неотрицательны).
    /// Это номер (с нуля) слота, в котором лежит точка `y`.
    pub fn find(&self, y: i64) -> usize {
        let n = self.len();
        if n == 0 {
            return 0;
        }
        let mut pos = 0usize;
        let mut rest = y;
        let mut step = 1usize << (usize::BITS - 1 - n.leading_zeros());
        while step > 0 {
            let next = pos + step;
            if next <= n && self.tree[next] <= rest {
                pos = next;
                rest -= self.tree[next];
            }
            step >>= 1;
        }
        pos
    }
}
