//! A static 2D k-d tree over points, for the range queries that cut point tiles and the radius queries that cluster.
//!
//! The items themselves are reordered into the tree (no separate index): each slice of more than [`NODE_SIZE`] items
//! is split at its median along x or y, alternating with depth, with the median item in the middle and the smaller
//! and larger items on either side. Building is a selection per level, `O(n log n)` in all; a query descends only into
//! the halves its box or circle reaches, and scans the small leaf slices.

/// Items per leaf: slices this short are scanned instead of split. (Clustering 100k points was fastest with 16,
/// against 8 and 64.)
const NODE_SIZE: usize = 16;

/// An item with a position in the plane.
pub(crate) trait Positioned {
    /// `[x, y]`.
    fn position(&self) -> [f64; 2];
}

/// A k-d tree holding its items (see the module docs).
#[derive(Clone, Debug, Default)]
pub(crate) struct KdTree<T> {
    items: Vec<T>,
}

impl<T: Positioned> KdTree<T> {
    /// Builds the tree, reordering `items`. Positions must not be NaN.
    pub fn new(mut items: Vec<T>) -> Self {
        sort(&mut items, 0);
        Self { items }
    }

    /// The items, in tree order: what query results index.
    pub fn items(&self) -> &[T] {
        &self.items
    }

    /// Whether the tree has no items.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Calls `f` with the index of every item in the box from `min` to `max` (inclusive), in an order that depends only
    /// on the tree.
    pub fn range(&self, min: [f64; 2], max: [f64; 2], mut f: impl FnMut(usize)) {
        let inside = |[x, y]: [f64; 2]| x >= min[0] && x <= max[0] && y >= min[1] && y <= max[1];
        self.visit(|axis, split| (min[axis] <= split, max[axis] >= split), inside, &mut f);
    }

    /// Calls `f` with the index of every item within `radius` of `center` (inclusive), in an order that depends only on
    /// the tree.
    pub fn within(&self, center: [f64; 2], radius: f64, mut f: impl FnMut(usize)) {
        let sq = radius * radius;
        let inside = |[x, y]: [f64; 2]| {
            let (dx, dy) = (x - center[0], y - center[1]);
            dx * dx + dy * dy <= sq
        };
        self.visit(|axis, split| (center[axis] - radius <= split, center[axis] + radius >= split), inside, &mut f);
    }

    /// Walks the tree: `sides(axis, split)` says whether the query reaches the lower and upper halves of a split,
    /// `inside(position)` whether an item matches.
    fn visit(
        &self,
        sides: impl Fn(usize, f64) -> (bool, bool),
        inside: impl Fn([f64; 2]) -> bool,
        f: &mut impl FnMut(usize),
    ) {
        // Slices still to visit: start, end and the axis they split on. Their depth is at most log2(n / NODE_SIZE).
        let mut stack: Vec<(usize, usize, usize)> = vec![(0, self.items.len(), 0)];
        while let Some((start, end, axis)) = stack.pop() {
            if end - start <= NODE_SIZE {
                for i in start..end {
                    if inside(self.items[i].position()) {
                        f(i);
                    }
                }
                continue;
            }
            let median = start + (end - start) / 2;
            let position = self.items[median].position();
            if inside(position) {
                f(median);
            }
            let (lower, upper) = sides(axis, position[axis]);
            if upper {
                stack.push((median + 1, end, 1 - axis));
            }
            if lower {
                stack.push((start, median, 1 - axis));
            }
        }
    }
}

/// Arranges `items` into a tree that splits on `axis` first.
fn sort<T: Positioned>(items: &mut [T], axis: usize) {
    if items.len() <= NODE_SIZE {
        return;
    }
    let median = items.len() / 2;
    items.select_nth_unstable_by(median, |a, b| a.position()[axis].total_cmp(&b.position()[axis]));
    let (lower, rest) = items.split_at_mut(median);
    sort(lower, 1 - axis);
    sort(&mut rest[1..], 1 - axis);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Item {
        x: f64,
        y: f64,
        id: usize,
    }

    impl Positioned for Item {
        fn position(&self) -> [f64; 2] {
            [self.x, self.y]
        }
    }

    fn items(n: usize) -> Vec<Item> {
        let mut state = 12345u64;
        let mut next = || {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 11) as f64 / (1u64 << 53) as f64
        };
        // Some exact duplicates and points on a grid, to test ties.
        (0..n)
            .map(|id| match id % 5 {
                0 => Item { x: (id % 7) as f64 / 7.0, y: 0.5, id },
                _ => Item { x: next(), y: next(), id },
            })
            .collect()
    }

    fn ids(tree: &KdTree<Item>, indices: Vec<usize>) -> Vec<usize> {
        let mut ids: Vec<usize> = indices.into_iter().map(|i| tree.items()[i].id).collect();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn queries_match_brute_force() {
        for n in [0, 1, 63, 64, 65, 1000, 5000] {
            let all = items(n);
            let tree = KdTree::new(all.clone());
            assert_eq!(tree.items().len(), n);
            assert_eq!(tree.is_empty(), n == 0);
            for (min, max) in [([0.2, 0.3], [0.5, 0.6]), ([0.0, 0.5], [1.0, 0.5]), ([0.9, 0.9], [0.1, 0.1])] {
                let mut found = Vec::new();
                tree.range(min, max, |i| found.push(i));
                let mut expected: Vec<usize> = all
                    .iter()
                    .filter(|p| p.x >= min[0] && p.x <= max[0] && p.y >= min[1] && p.y <= max[1])
                    .map(|p| p.id)
                    .collect();
                expected.sort_unstable();
                assert_eq!(ids(&tree, found), expected, "range {min:?}–{max:?} of {n}");
            }
            for (center, radius) in [([0.5, 0.5], 0.1), ([0.0, 0.0], 0.3), ([3.0 / 7.0, 0.5], 0.0)] {
                let mut found = Vec::new();
                tree.within(center, radius, |i| found.push(i));
                let mut expected: Vec<usize> = all
                    .iter()
                    .filter(|p| (p.x - center[0]).powi(2) + (p.y - center[1]).powi(2) <= radius * radius)
                    .map(|p| p.id)
                    .collect();
                expected.sort_unstable();
                assert_eq!(ids(&tree, found), expected, "within {radius} of {center:?} of {n}");
            }
        }
    }

    #[test]
    fn every_item_is_found_once() {
        let tree = KdTree::new(items(3000));
        let mut found = Vec::new();
        tree.range([0.0, 0.0], [1.0, 1.0], |i| found.push(i));
        found.sort_unstable();
        assert_eq!(found, (0..3000).collect::<Vec<_>>());
    }
}
