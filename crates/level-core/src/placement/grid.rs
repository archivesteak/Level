//! The collision grid: what one placement pass has placed so far, for "does this shape fit?" questions.
//!
//! A uniform grid of square cells over the area placement cares about (the viewport plus a margin). Each cell lists
//! the shapes overlapping it by their bounding box, boxes and circles alike, in one contiguous list (a circle's centre
//! and radius sit in a side list for the exact test). A query reads the lists of the cells its bounds touch, rejects
//! most entries with a branch-free box test, tests exact geometry on the rest and stops at the first hit. A shape
//! partly outside the area lives in the edge cells and still collides exactly with everything it touches.
//!
//! Why a grid and not a tree: labels are small and alike in size, the area is bounded, and a pass inserts and queries
//! a few thousand shapes once and then throws them all away. A grid inserts and queries in constant time with nothing
//! to balance, and [`reset`](CollisionGrid::reset) empties it while keeping every cell's memory, so a pass in steady
//! state allocates nothing. docs/PLAN.md §2 measured 0.2 ms per 4,500 candidates with a grid against 1.3 ms with rstar.
//!
//! The cell size, [`DEFAULT_CELL_SIZE`] (24 px, about 1.5 label heights), was picked by measurement: full passes over
//! the 4,500 downtown candidates of `benches/placement.rs`, the fastest of 1,500 per size with the sizes interleaved
//! (the machine was loaded, so single runs were too noisy to compare). 16, 24 and 32 px cells came out within 2 % of
//! each other, while 48 px cells were 2 % slower than 24 px ones, 64 px 3 % and 96 px 9–10 %: bigger cells hold more
//! shapes a query must reject. 24 px sits in the flat part with 2.25 times fewer cells (and fewer copies of each shape)
//! than 16 px. Before placement rechecked a hidden label's last blocker first, when every hidden label cost queries, the
//! spread was wider: against 32 px, 48 px cells were 6–8 % slower, 64 px 14 % and 96 px a third.
//!
//! Shapes collide when their **interiors** intersect: touching edges don't collide, and shapes without area (a box
//! with no width or height, a circle with no radius) or with a non-finite coordinate collide with nothing and are
//! never stored.

use std::ops::Range;

/// The default cell size in logical px, picked by measurement (see the module docs).
pub const DEFAULT_CELL_SIZE: f32 = 24.0;

/// At most this many cells along each axis: a huge viewport gets bigger cells, not unbounded memory.
const MAX_CELLS_PER_AXIS: usize = 256;

/// Where a symbol collides on screen: an axis-aligned box, in logical px (origin top-left, y down).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CollisionBox {
    /// The top-left corner.
    pub min: [f32; 2],
    /// The bottom-right corner.
    pub max: [f32; 2],
}

impl CollisionBox {
    /// A box from its top-left and bottom-right corners.
    pub const fn new(min: [f32; 2], max: [f32; 2]) -> Self {
        Self { min, max }
    }

    /// A box of `size` centred on `center`.
    pub fn centered(center: [f32; 2], size: [f32; 2]) -> Self {
        let half = [size[0] * 0.5, size[1] * 0.5];
        Self { min: [center[0] - half[0], center[1] - half[1]], max: [center[0] + half[0], center[1] + half[1]] }
    }

    /// The box moved by `offset`.
    pub fn translated(self, offset: [f32; 2]) -> Self {
        Self {
            min: [self.min[0] + offset[0], self.min[1] + offset[1]],
            max: [self.max[0] + offset[0], self.max[1] + offset[1]],
        }
    }

    /// Whether every coordinate is finite.
    pub fn is_finite(&self) -> bool {
        self.min[0].is_finite() && self.min[1].is_finite() && self.max[0].is_finite() && self.max[1].is_finite()
    }

    /// Whether it can collide: finite, with a positive width and height.
    pub fn is_solid(&self) -> bool {
        self.is_finite() && self.min[0] < self.max[0] && self.min[1] < self.max[1]
    }

    /// Whether the two interiors intersect (touching edges don't).
    pub fn intersects(&self, other: &CollisionBox) -> bool {
        self.is_solid() && other.is_solid() && rects_overlap(&self.rect(), &other.rect())
    }

    /// Whether the box's interior and the circle's intersect.
    pub fn intersects_circle(&self, circle: &CollisionCircle) -> bool {
        self.is_solid() && circle.is_solid() && rect_hits_disc(&self.rect(), &circle.disc())
    }

    fn rect(&self) -> Rect {
        [self.min[0], self.min[1], self.max[0], self.max[1]]
    }
}

/// Where a line label collides on screen: one of the circles along its projected path, in logical px.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CollisionCircle {
    /// The centre.
    pub center: [f32; 2],
    /// The radius.
    pub radius: f32,
}

impl CollisionCircle {
    /// A circle from its centre and radius.
    pub const fn new(center: [f32; 2], radius: f32) -> Self {
        Self { center, radius }
    }

    /// The circle moved by `offset`.
    pub fn translated(self, offset: [f32; 2]) -> Self {
        Self { center: [self.center[0] + offset[0], self.center[1] + offset[1]], radius: self.radius }
    }

    /// Whether the centre and radius are finite.
    pub fn is_finite(&self) -> bool {
        self.center[0].is_finite() && self.center[1].is_finite() && self.radius.is_finite()
    }

    /// Whether it can collide: finite, with a positive radius.
    pub fn is_solid(&self) -> bool {
        self.is_finite() && self.radius > 0.0
    }

    /// The smallest box around it (a negative radius counts as zero).
    pub fn bounds(&self) -> CollisionBox {
        let r = self.radius.max(0.0);
        CollisionBox::new([self.center[0] - r, self.center[1] - r], [self.center[0] + r, self.center[1] + r])
    }

    /// Whether the two interiors intersect (touching circles don't).
    pub fn intersects(&self, other: &CollisionCircle) -> bool {
        self.is_solid() && other.is_solid() && discs_overlap(&self.disc(), &other.disc())
    }

    fn disc(&self) -> Disc {
        [self.center[0], self.center[1], self.radius]
    }
}

/// A box as stored: min x, min y, max x, max y.
type Rect = [f32; 4];
/// A circle as stored: centre x, centre y, radius.
type Disc = [f32; 3];

#[inline]
fn rects_overlap(a: &Rect, b: &Rect) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// The distance from the circle's centre to the (closed) box is less than the radius.
#[inline]
fn rect_hits_disc(r: &Rect, d: &Disc) -> bool {
    let dx = (r[0] - d[0]).max(d[0] - r[2]).max(0.0);
    let dy = (r[1] - d[1]).max(d[1] - r[3]).max(0.0);
    dx * dx + dy * dy < d[2] * d[2]
}

#[inline]
fn discs_overlap(a: &Disc, b: &Disc) -> bool {
    let (dx, dy, r) = (a[0] - b[0], a[1] - b[1], a[2] + b[2]);
    dx * dx + dy * dy < r * r
}

/// Marks an [`Entry`] that is a box, not a circle.
const NOT_A_CIRCLE: u32 = u32::MAX;

/// The owner of shapes inserted through the public API.
pub(super) const NO_OWNER: u32 = u32::MAX;

/// A stored shape in a cell: its bounding box, for a circle where its centre and radius are, and who inserted it.
#[derive(Clone, Copy, Debug)]
struct Entry {
    rect: Rect,
    /// Index into [`CollisionGrid::discs`], or [`NOT_A_CIRCLE`].
    disc: u32,
    /// Placement's name for the shape (its candidate and which part), or [`NO_OWNER`]: a query that hits reports it,
    /// so placement can remember what blocked a label and tell shown shapes from ones waiting to be shown.
    owner: u32,
}

/// Whether the two boxes' interiors overlap, without branches: queries test many entries, most of them misses.
#[inline(always)]
fn rects_overlap_flat(a: &Rect, b: &Rect) -> bool {
    (a[0] < b[2]) & (b[0] < a[2]) & (a[1] < b[3]) & (b[1] < a[3])
}

/// Whether [`CollisionGrid::finite_box_hit`] for the (finite) box `q` would hit the box `stored` if the grid held it:
/// the very tests a query makes, so placement can recheck a known obstacle without a query and agree with the grid to
/// the last bit.
pub(super) fn box_finds_box(q: &CollisionBox, stored: &CollisionBox) -> bool {
    q.min[0] < q.max[0] && q.min[1] < q.max[1] && stored.is_solid() && rects_overlap_flat(&q.rect(), &stored.rect())
}

/// [`box_finds_box`] for a stored circle.
pub(super) fn box_finds_circle(q: &CollisionBox, stored: &CollisionCircle) -> bool {
    let rect = q.rect();
    q.min[0] < q.max[0]
        && q.min[1] < q.max[1]
        && stored.is_solid()
        && rects_overlap_flat(&rect, &stored.bounds().rect())
        && rect_hits_disc(&rect, &stored.disc())
}

/// Whether [`CollisionGrid::finite_circle_hit`] for the (finite) circle `q` would hit the box `stored` if the grid
/// held it (see [`box_finds_box`]).
pub(super) fn circle_finds_box(q: &CollisionCircle, stored: &CollisionBox) -> bool {
    q.radius > 0.0
        && stored.is_solid()
        && rects_overlap_flat(&q.bounds().rect(), &stored.rect())
        && rect_hits_disc(&stored.rect(), &q.disc())
}

/// [`circle_finds_box`] for a stored circle.
pub(super) fn circle_finds_circle(q: &CollisionCircle, stored: &CollisionCircle) -> bool {
    q.radius > 0.0
        && stored.is_solid()
        && rects_overlap_flat(&q.bounds().rect(), &stored.bounds().rect())
        && discs_overlap(&q.disc(), &stored.disc())
}

/// A uniform grid of placed shapes over an area (see the module docs). Reset it at the start of every pass.
#[derive(Clone, Debug)]
pub struct CollisionGrid {
    /// The cell size asked for.
    asked: f32,
    /// The cell size in use: `asked`, or more for an area wider than [`MAX_CELLS_PER_AXIS`] cells.
    cell: f32,
    inv_cell: f32,
    area: CollisionBox,
    cols: usize,
    rows: usize,
    /// The last column's and row's index, as floats.
    last: [f32; 2],
    /// Row-major, `cols × rows`: every shape overlapping the cell, boxes and circles alike (by their bounding box).
    cells: Vec<Vec<Entry>>,
    /// The circles' centres and radii, for the exact test once bounding boxes overlap.
    discs: Vec<Disc>,
    len: usize,
}

impl Default for CollisionGrid {
    fn default() -> Self {
        Self::new(DEFAULT_CELL_SIZE)
    }
}

impl CollisionGrid {
    /// An empty grid with square cells of `cell_size` logical px (at least 1; [`DEFAULT_CELL_SIZE`] if not finite),
    /// covering nothing until [`reset`](Self::reset).
    pub fn new(cell_size: f32) -> Self {
        let asked = if cell_size.is_finite() { cell_size.max(1.0) } else { DEFAULT_CELL_SIZE };
        Self {
            asked,
            cell: asked,
            inv_cell: 1.0 / asked,
            area: CollisionBox::default(),
            cols: 1,
            rows: 1,
            last: [0.0; 2],
            cells: vec![Vec::new()],
            discs: Vec::new(),
            len: 0,
        }
    }

    /// Empties the grid and makes it cover `area` (an empty area if it isn't finite). Cells keep their memory, so a
    /// grid reset to the same area every pass stops allocating once it has seen the densest pass.
    pub fn reset(&mut self, area: CollisionBox) {
        let area = if area.is_finite() { area } else { CollisionBox::default() };
        let width = (area.max[0] - area.min[0]).max(0.0);
        let height = (area.max[1] - area.min[1]).max(0.0);
        let limit = MAX_CELLS_PER_AXIS as f32;
        let cell = self.asked.max(width / limit).max(height / limit);
        // `as` saturates; the index clamp in `span` covers any rounding at the far edges.
        let count = |extent: f32| ((extent / cell).ceil() as usize).clamp(1, MAX_CELLS_PER_AXIS);
        (self.cols, self.rows) = (count(width), count(height));
        self.last = [(self.cols - 1) as f32, (self.rows - 1) as f32];
        (self.cell, self.inv_cell, self.area) = (cell, 1.0 / cell, area);
        let n = self.cols * self.rows;
        for cell in self.cells.iter_mut().take(n) {
            cell.clear();
        }
        self.cells.resize_with(n, Vec::new);
        self.discs.clear();
        self.len = 0;
    }

    /// Empties the grid, keeping its area and memory.
    pub fn clear(&mut self) {
        self.reset(self.area);
    }

    /// The area the cells cover.
    pub fn area(&self) -> CollisionBox {
        self.area
    }

    /// The cell size in use (more than asked for when the area is wider than 256 cells).
    pub fn cell_size(&self) -> f32 {
        self.cell
    }

    /// How many shapes are stored.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether nothing is stored.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Stores a box (nothing happens if it [can't collide](CollisionBox::is_solid)).
    pub fn insert_box(&mut self, b: &CollisionBox) {
        self.insert_owned_box(b, NO_OWNER);
    }

    /// Stores a circle (nothing happens if it [can't collide](CollisionCircle::is_solid)).
    pub fn insert_circle(&mut self, c: &CollisionCircle) {
        self.insert_owned_circle(c, NO_OWNER);
    }

    /// [`insert_box`](Self::insert_box), recording who inserted it.
    pub(super) fn insert_owned_box(&mut self, b: &CollisionBox, owner: u32) {
        if b.is_solid() {
            self.insert(Entry { rect: b.rect(), disc: NOT_A_CIRCLE, owner });
        }
    }

    /// [`insert_circle`](Self::insert_circle), recording who inserted it.
    pub(super) fn insert_owned_circle(&mut self, c: &CollisionCircle, owner: u32) {
        if c.is_solid() {
            let disc = self.discs.len() as u32;
            self.discs.push(c.disc());
            self.insert(Entry { rect: c.bounds().rect(), disc, owner });
        }
    }

    fn insert(&mut self, entry: Entry) {
        let r = entry.rect;
        let (cols, rows) = self.span([r[0], r[1]], [r[2], r[3]]);
        for row in rows {
            let start = row * self.cols;
            for cell in &mut self.cells[start + cols.start..start + cols.end] {
                cell.push(entry);
            }
        }
        self.len += 1;
    }

    /// Removes one stored copy of exactly this box. Returns whether there was one.
    pub fn remove_box(&mut self, b: &CollisionBox) -> bool {
        if !b.is_solid() {
            return false;
        }
        let rect = b.rect();
        let (cols, rows) = self.span(b.min, b.max);
        let mut found = false;
        for row in rows {
            let start = row * self.cols;
            for cell in &mut self.cells[start + cols.start..start + cols.end] {
                if let Some(i) = cell.iter().position(|e| e.disc == NOT_A_CIRCLE && e.rect == rect) {
                    cell.swap_remove(i);
                    found = true;
                }
            }
        }
        self.len -= usize::from(found);
        found
    }

    /// Whether the box's interior intersects any stored shape's.
    pub fn hits_box(&self, b: &CollisionBox) -> bool {
        b.is_finite() && self.finite_box_hit(b).is_some()
    }

    /// For a box already known to be finite (placement checks that once per candidate): the owner of a stored shape
    /// its interior intersects, if any.
    pub(super) fn finite_box_hit(&self, b: &CollisionBox) -> Option<u32> {
        if self.len == 0 || !(b.min[0] < b.max[0] && b.min[1] < b.max[1]) {
            return None;
        }
        let q = b.rect();
        self.first_near(&q, |e| e.disc == NOT_A_CIRCLE || rect_hits_disc(&q, &self.discs[e.disc as usize]))
    }

    /// Whether the circle's interior intersects any stored shape's.
    pub fn hits_circle(&self, c: &CollisionCircle) -> bool {
        c.is_finite() && self.finite_circle_hit(c).is_some()
    }

    /// For a circle already known to be finite: the owner of a stored shape its interior intersects, if any.
    pub(super) fn finite_circle_hit(&self, c: &CollisionCircle) -> Option<u32> {
        if self.len == 0 || c.radius <= 0.0 {
            return None;
        }
        let q = c.disc();
        self.first_near(&c.bounds().rect(), |e| match e.disc {
            NOT_A_CIRCLE => rect_hits_disc(&e.rect, &q),
            disc => discs_overlap(&q, &self.discs[disc as usize]),
        })
    }

    /// For a finite box: calls `visit` with the owner of every stored shape its interior intersects (a shape spanning
    /// several cells may come more than once) until `visit` returns false. Returns false if it did.
    pub(super) fn visit_box_hits(&self, b: &CollisionBox, visit: impl FnMut(u32) -> bool) -> bool {
        if self.len == 0 || !(b.min[0] < b.max[0] && b.min[1] < b.max[1]) {
            return true;
        }
        let q = b.rect();
        self.visit_near(&q, |e| e.disc == NOT_A_CIRCLE || rect_hits_disc(&q, &self.discs[e.disc as usize]), visit)
    }

    /// [`visit_box_hits`](Self::visit_box_hits) for a finite circle.
    pub(super) fn visit_circle_hits(&self, c: &CollisionCircle, visit: impl FnMut(u32) -> bool) -> bool {
        if self.len == 0 || c.radius <= 0.0 {
            return true;
        }
        let q = c.disc();
        let hits = |e: &Entry| match e.disc {
            NOT_A_CIRCLE => rect_hits_disc(&e.rect, &q),
            disc => discs_overlap(&q, &self.discs[disc as usize]),
        };
        self.visit_near(&c.bounds().rect(), hits, visit)
    }

    /// Calls `visit` with the owner of each stored shape whose bounding box overlaps `bounds` and that passes the
    /// exact test `hits`, until it returns false. Returns false if it did.
    fn visit_near(&self, bounds: &Rect, hits: impl Fn(&Entry) -> bool, mut visit: impl FnMut(u32) -> bool) -> bool {
        let (cols, rows) = self.span([bounds[0], bounds[1]], [bounds[2], bounds[3]]);
        for row in rows {
            let start = row * self.cols;
            for cell in &self.cells[start + cols.start..start + cols.end] {
                for e in cell {
                    if rects_overlap_flat(bounds, &e.rect) && hits(e) && !visit(e.owner) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// The owner of the first stored shape whose bounding box overlaps `bounds` and that passes the exact test `hits`.
    #[inline(always)]
    fn first_near(&self, bounds: &Rect, hits: impl Fn(&Entry) -> bool) -> Option<u32> {
        let (cols, rows) = self.span([bounds[0], bounds[1]], [bounds[2], bounds[3]]);
        for row in rows {
            let start = row * self.cols;
            for cell in &self.cells[start + cols.start..start + cols.end] {
                for e in cell {
                    if rects_overlap_flat(bounds, &e.rect) && hits(e) {
                        return Some(e.owner);
                    }
                }
            }
        }
        None
    }

    /// The columns and rows of the cells a finite box touches, clamped to the grid: anything beyond an edge lands in
    /// the edge cells. Two shapes whose interiors intersect always share a cell (the intersection's points map to a
    /// cell in both spans), which is all a query needs; the exact test does the rest.
    #[inline]
    fn span(&self, min: [f32; 2], max: [f32; 2]) -> (Range<usize>, Range<usize>) {
        // Clamped as floats first (`max` also turns NaN into 0), so the conversion needs no saturation checks.
        let index =
            |v: f32, axis: usize| ((v - self.area.min[axis]) * self.inv_cell).max(0.0).min(self.last[axis]) as usize;
        let (x0, x1) = (index(min[0], 0), index(max[0], 0));
        let (y0, y1) = (index(min[1], 1), index(max[1], 1));
        (x0..x1 + 1, y0..y1 + 1)
    }

    /// The memory held by every cell, in shapes (for tests of the reuse promise).
    #[cfg(test)]
    fn capacity(&self) -> usize {
        self.cells.iter().map(Vec::capacity).sum::<usize>() + self.discs.capacity()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(x0: f32, y0: f32, x1: f32, y1: f32) -> CollisionBox {
        CollisionBox::new([x0, y0], [x1, y1])
    }

    fn c(x: f32, y: f32, r: f32) -> CollisionCircle {
        CollisionCircle::new([x, y], r)
    }

    fn grid() -> CollisionGrid {
        let mut grid = CollisionGrid::new(32.0);
        grid.reset(b(-100.0, -100.0, 500.0, 400.0));
        grid
    }

    #[test]
    fn boxes_collide_only_when_their_interiors_overlap() {
        let a = b(0.0, 0.0, 10.0, 10.0);
        for (other, hit) in [
            (b(5.0, 5.0, 15.0, 15.0), true),
            (b(2.0, 2.0, 3.0, 3.0), true),         // inside
            (b(-5.0, -5.0, 20.0, 20.0), true),     // around
            (b(10.0, 0.0, 20.0, 10.0), false),     // shares the right edge
            (b(0.0, 10.0, 10.0, 20.0), false),     // shares the bottom edge
            (b(10.0, 10.0, 20.0, 20.0), false),    // shares a corner
            (b(9.999, 0.0, 20.0, 10.0), true),     // just over the edge
            (b(10.001, 0.0, 20.0, 10.0), false),   // just past it
            (b(5.0, 5.0, 5.0, 8.0), false),        // no width
            (b(f32::NAN, 0.0, 20.0, 10.0), false), // not finite
        ] {
            assert_eq!(a.intersects(&other), hit, "{other:?}");
            assert_eq!(other.intersects(&a), hit, "{other:?}");
            let mut g = grid();
            g.insert_box(&a);
            assert_eq!(g.hits_box(&other), hit, "grid: {other:?}");
            let mut g = grid();
            g.insert_box(&other);
            assert_eq!(g.hits_box(&a), hit, "grid, reversed: {other:?}");
        }
    }

    #[test]
    fn circles_collide_only_when_their_interiors_overlap() {
        let a = c(0.0, 0.0, 5.0);
        for (other, hit) in [
            (c(9.0, 0.0, 5.0), true),
            (c(10.0, 0.0, 5.0), false), // touching
            (c(6.0, 8.0, 5.0), false),  // touching diagonally: distance 10
            (c(6.0, 8.0, 5.001), true),
            (c(0.0, 0.0, 1.0), true),   // inside
            (c(1.0, 1.0, 0.0), false),  // no radius
            (c(1.0, 1.0, -3.0), false), // negative radius
            (c(f32::INFINITY, 0.0, 5.0), false),
        ] {
            assert_eq!(a.intersects(&other), hit, "{other:?}");
            let mut g = grid();
            g.insert_circle(&a);
            assert_eq!(g.hits_circle(&other), hit, "grid: {other:?}");
            let mut g = grid();
            g.insert_circle(&other);
            assert_eq!(g.hits_circle(&a), hit, "grid, reversed: {other:?}");
        }
    }

    #[test]
    fn boxes_and_circles_collide_only_when_their_interiors_overlap() {
        let a = b(0.0, 0.0, 10.0, 10.0);
        for (circle, hit) in [
            (c(5.0, 5.0, 1.0), true),    // inside
            (c(5.0, 5.0, 50.0), true),   // around
            (c(15.0, 5.0, 5.0), false),  // touching the right edge
            (c(15.0, 5.0, 5.01), true),  // just over it
            (c(5.0, -5.0, 5.0), false),  // touching the top edge
            (c(13.0, 14.0, 5.0), false), // touching the corner: 3-4-5
            (c(13.0, 14.0, 5.01), true),
            (c(12.0, 12.0, 2.0), false), // past the corner, within the bounding box
            (c(5.0, 5.0, 0.0), false),   // no radius
        ] {
            assert_eq!(a.intersects_circle(&circle), hit, "{circle:?}");
            let mut g = grid();
            g.insert_box(&a);
            assert_eq!(g.hits_circle(&circle), hit, "grid: {circle:?}");
            let mut g = grid();
            g.insert_circle(&circle);
            assert_eq!(g.hits_box(&a), hit, "grid, reversed: {circle:?}");
        }
    }

    #[test]
    fn shapes_across_cells_are_found_from_every_cell() {
        let mut g = grid();
        // Spans many cells: any query touching any part of it hits.
        g.insert_box(&b(-50.0, 20.0, 300.0, 30.0));
        for x in (-45..300).step_by(7) {
            assert!(g.hits_box(&b(x as f32, 25.0, x as f32 + 1.0, 26.0)), "x = {x}");
        }
        assert!(!g.hits_box(&b(0.0, 30.0, 300.0, 40.0)));
        g.insert_circle(&c(200.0, 200.0, 70.0));
        assert!(g.hits_box(&b(200.0, 131.0, 201.0, 132.0)));
        assert!(!g.hits_box(&b(250.0, 250.0, 260.0, 260.0))); // in the circle's bounding box, outside the circle
        assert_eq!(g.len(), 2);
    }

    #[test]
    fn shapes_beyond_the_area_still_collide() {
        // The margin is part of the area; shapes partly or wholly beyond it sit in the edge cells.
        let mut g = grid();
        let straddling = b(-130.0, 50.0, -60.0, 60.0);
        g.insert_box(&straddling);
        assert!(g.hits_box(&b(-80.0, 55.0, -70.0, 56.0)), "the part inside the area");
        assert!(g.hits_box(&b(-125.0, 55.0, -120.0, 56.0)), "the part beyond it");
        assert!(!g.hits_box(&b(-200.0, 55.0, -131.0, 56.0)), "further out, but not touching");
        g.insert_circle(&c(700.0, 700.0, 10.0));
        assert!(g.hits_circle(&c(705.0, 705.0, 1.0)));
        assert!(!g.hits_circle(&c(750.0, 750.0, 1.0)));
    }

    #[test]
    fn removing_takes_out_one_copy() {
        let mut g = grid();
        let a = b(10.0, 10.0, 120.0, 30.0);
        g.insert_box(&a);
        g.insert_box(&a);
        g.insert_box(&b(200.0, 10.0, 220.0, 30.0));
        assert!(g.remove_box(&a));
        assert!(g.hits_box(&b(50.0, 15.0, 51.0, 16.0)), "the other copy is still there");
        assert!(g.remove_box(&a));
        assert!(!g.hits_box(&b(50.0, 15.0, 51.0, 16.0)));
        assert!(!g.remove_box(&a) && !g.remove_box(&b(10.0, 10.0, 120.0, 31.0)));
        assert_eq!(g.len(), 1);
        assert!(g.hits_box(&b(210.0, 15.0, 211.0, 16.0)));
    }

    #[test]
    fn empty_shapes_are_never_stored() {
        let mut g = grid();
        g.insert_box(&b(10.0, 10.0, 10.0, 50.0));
        g.insert_box(&b(10.0, 10.0, 5.0, 5.0));
        g.insert_circle(&c(10.0, 10.0, 0.0));
        g.insert_box(&b(f32::NAN, 0.0, 1.0, 1.0));
        g.insert_box(&b(f32::NEG_INFINITY, 0.0, f32::INFINITY, 1.0));
        assert!(g.is_empty());
        assert!(!g.hits_box(&b(-100.0, -100.0, 500.0, 400.0)));
    }

    #[test]
    fn reset_clears_and_keeps_the_memory() {
        let mut g = grid();
        let area = g.area();
        let shapes: Vec<CollisionBox> =
            (0..200).map(|i| b((i % 20) as f32 * 20.0, (i / 20) as f32 * 30.0, 0.0, 0.0)).collect();
        let shapes: Vec<CollisionBox> =
            shapes.iter().map(|s| CollisionBox::new(s.min, [s.min[0] + 60.0, s.min[1] + 16.0])).collect();
        for s in &shapes {
            g.insert_box(s);
        }
        g.insert_circle(&c(100.0, 100.0, 20.0));
        let capacity = g.capacity();
        for _ in 0..5 {
            g.reset(area);
            assert!(g.is_empty());
            assert!(shapes.iter().all(|s| !g.hits_box(s)), "nothing left over");
            for s in &shapes {
                assert!(!g.hits_box(s) || shapes.iter().any(|o| o != s && o.intersects(s)));
                g.insert_box(s);
            }
            g.insert_circle(&c(100.0, 100.0, 20.0));
            assert_eq!(g.capacity(), capacity, "no cell grew");
        }
        g.clear();
        assert!(g.is_empty() && g.area() == area);
    }

    #[test]
    fn huge_and_broken_areas_stay_bounded() {
        let mut g = CollisionGrid::new(32.0);
        g.reset(b(0.0, 0.0, 1e6, 1e6));
        assert!(g.cols <= MAX_CELLS_PER_AXIS && g.rows <= MAX_CELLS_PER_AXIS);
        assert!(g.cell_size() >= 1e6 / MAX_CELLS_PER_AXIS as f32);
        g.insert_box(&b(5e5, 5e5, 5e5 + 10.0, 5e5 + 10.0));
        assert!(g.hits_box(&b(5e5 + 5.0, 5e5 + 5.0, 5e5 + 6.0, 5e5 + 6.0)));
        g.reset(b(f32::NAN, 0.0, 10.0, 10.0));
        assert_eq!((g.cols, g.rows), (1, 1));
        g.insert_box(&b(0.0, 0.0, 10.0, 10.0));
        assert!(g.hits_box(&b(5.0, 5.0, 6.0, 6.0)));
        assert_eq!(CollisionGrid::new(f32::NAN).cell_size(), DEFAULT_CELL_SIZE);
        assert_eq!(CollisionGrid::new(0.0).cell_size(), 1.0);
    }
}
