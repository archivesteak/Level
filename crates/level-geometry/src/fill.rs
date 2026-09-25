//! Polygon triangulation for fill layers.

use std::cmp::Ordering;
use std::fmt;
use std::ops::Range;

use earcut::Earcut;

use crate::GeometryError;
use crate::clip;

/// The most vertices one polygon (exterior plus holes, after duplicate points are removed) may have.
///
/// This keeps earcut's internal node storage well inside its 32-bit limits. Real tile polygons have at most a few
/// thousand vertices.
pub const MAX_POLYGON_VERTICES: usize = 1 << 24;

/// Vertex and index data for fills, ready to upload to the GPU.
///
/// Many polygons (a whole tile, or one layer of it) share one pair of buffers. Indices are absolute positions in
/// [`vertices`](Self::vertices), because the renderer always draws with base vertex 0: GLES 3.0 cannot offset
/// indices.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FillBuffers {
    /// Vertex positions in tile units. Upload as `Sint16x2`.
    pub vertices: Vec<[i16; 2]>,
    /// Triangle list: three indices into [`vertices`](Self::vertices) per triangle. Upload as `Uint32`.
    pub indices: Vec<u32>,
}

impl FillBuffers {
    /// Creates empty buffers.
    #[must_use]
    pub const fn new() -> Self {
        Self { vertices: Vec::new(), indices: Vec::new() }
    }

    /// Removes all vertices and indices, keeping the allocations for reuse.
    pub fn clear(&mut self) {
        self.vertices.clear();
        self.indices.clear();
    }

    /// Whether the buffers contain no triangles.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    /// The vertex data as bytes, for a GPU upload.
    #[must_use]
    pub fn vertex_bytes(&self) -> &[u8] {
        bytemuck::cast_slice(&self.vertices)
    }

    /// The index data as bytes, for a GPU upload.
    #[must_use]
    pub fn index_bytes(&self) -> &[u8] {
        bytemuck::cast_slice(&self.indices)
    }
}

/// Twice the signed area of `ring` (the surveyor's formula), exactly.
///
/// The ring is implicitly closed; a repeated closing point is harmless. In tile coordinates (y down) a positive
/// value means the ring is clockwise on screen, which is how MVT marks an exterior ring; a negative value marks a
/// hole.
#[must_use]
pub fn ring_area2(ring: &[[i32; 2]]) -> i128 {
    let Some(&last) = ring.last() else { return 0 };
    let mut prev = last;
    let mut sum: i128 = 0;
    for &p in ring {
        sum += i128::from(prev[0]) * i128::from(p[1]) - i128::from(p[0]) * i128::from(prev[1]);
        prev = p;
    }
    sum
}

/// Triangulates polygons into [`FillBuffers`].
///
/// Keep one per worker thread and reuse it: it owns the triangulator and every scratch buffer, so steady-state
/// tessellation does not allocate beyond the growth of the output buffers.
///
/// # Output
///
/// - Vertices are the input points as `i16`, with consecutive duplicates and a repeated closing point removed.
///   Points that earcut finds redundant (for example collinear ones) stay in the vertex range but are not used by
///   any triangle.
/// - Indices are absolute. Every triangle has positive signed area `(b - a) × (c - a)` in tile coordinates, so it
///   appears clockwise on screen (y down), the same winding as [`LineTessellator`](crate::LineTessellator) output.
///   earcut's triangles are re-wound where needed (it can reverse some for self-intersecting rings), and triangles
///   without area are dropped.
/// - Coordinates beyond the `i16` range are clipped to it. The edges keep their direction; only the new points on
///   the border are rounded to whole units.
///
/// Convex polygons without holes (about half of a downtown tile, mostly buildings) are triangulated as a fan, which an
/// exact integer test makes safe; everything else goes through earcut on `f64`, whose orientation tests are then
/// exact for `i16` coordinates.
pub struct FillTessellator {
    earcut: Earcut<f64>,
    triangles: Vec<u32>,
    holes: Vec<u32>,
    clipped: Vec<[i32; 2]>,
    clip_tmp: Vec<[i32; 2]>,
}

impl Default for FillTessellator {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for FillTessellator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FillTessellator").finish_non_exhaustive()
    }
}

impl FillTessellator {
    /// Creates a tessellator with empty scratch buffers.
    #[must_use]
    pub fn new() -> Self {
        Self {
            earcut: Earcut::new(),
            triangles: Vec::new(),
            holes: Vec::new(),
            clipped: Vec::new(),
            clip_tmp: Vec::new(),
        }
    }

    /// Triangulates one polygon and appends it to `out`.
    ///
    /// `rings[0]` is the exterior ring and the rest are holes. Winding does not matter, and each ring may or may not
    /// repeat its first point at the end.
    ///
    /// Returns the range of vertices appended to `out.vertices`. Degenerate input is not an error: a polygon with no
    /// rings, fewer than three distinct points or zero area appends nothing and returns an empty range. Holes with
    /// zero area are ignored.
    ///
    /// # Errors
    ///
    /// - [`GeometryError::TooManyVertices`] if the polygon has more than [`MAX_POLYGON_VERTICES`] points.
    /// - [`GeometryError::BufferFull`] if `out` could no longer be addressed with `u32` indices.
    ///
    /// On error nothing is appended.
    pub fn tessellate(&mut self, rings: &[&[[i32; 2]]], out: &mut FillBuffers) -> Result<Range<u32>, GeometryError> {
        let start = out.vertices.len();
        check_start(start)?;
        let Some((exterior, holes)) = rings.split_first() else { return Ok(range(start, start)) };
        self.holes.clear();
        if !self.append_ring(exterior, out).1 {
            return Ok(range(start, start));
        }
        for hole in holes {
            let ring_start = out.vertices.len();
            if self.append_ring(hole, out).1 {
                check_limits(start, out).inspect_err(|_| out.vertices.truncate(start))?;
                // Fits: the polygon has at most MAX_POLYGON_VERTICES vertices.
                self.holes.push((ring_start - start) as u32);
            }
        }
        check_limits(start, out).inspect_err(|_| out.vertices.truncate(start))?;
        self.triangulate(start, out.vertices.len(), out);
        Ok(range(start, out.vertices.len()))
    }

    /// Triangulates every polygon in an MVT polygon feature and appends them to `out`.
    ///
    /// Rings are grouped by winding, as the MVT specification defines: a ring with positive
    /// [`ring_area2`] (clockwise on screen) starts a new polygon, and each following ring with negative area is one
    /// of its holes. Rings with zero area, and holes that come before any exterior ring, are skipped.
    ///
    /// Returns the range of vertices appended for all polygons together.
    ///
    /// # Errors
    ///
    /// As [`tessellate`](Self::tessellate). On error, the polygons before the failing one stay in `out` and the
    /// failing one is removed.
    pub fn tessellate_multipolygon<'a>(
        &mut self,
        rings: impl IntoIterator<Item = &'a [[i32; 2]]>,
        out: &mut FillBuffers,
    ) -> Result<Range<u32>, GeometryError> {
        let start = out.vertices.len();
        check_start(start)?;
        // The first vertex of the polygon being assembled at the end of the buffer.
        let mut base: Option<usize> = None;
        for ring in rings {
            let ring_start = out.vertices.len();
            let (sign, usable) = self.append_ring(ring, out);
            match sign {
                Ordering::Greater => {
                    // A new exterior: the previous polygon is complete. Triangulating it can remove its vertices,
                    // which moves this ring down.
                    let ring_len = out.vertices.len() - ring_start;
                    if let Some(b) = base.take() {
                        self.triangulate(b, ring_start, out);
                    }
                    let ring_start = out.vertices.len() - ring_len;
                    // An exterior that clipping removed takes its holes with it.
                    if usable {
                        check_limits(ring_start, out).inspect_err(|_| out.vertices.truncate(ring_start))?;
                        self.holes.clear();
                        base = Some(ring_start);
                    }
                }
                Ordering::Less => match base {
                    Some(b) if usable => {
                        check_limits(b, out).inspect_err(|_| out.vertices.truncate(b))?;
                        // Fits: the polygon has at most MAX_POLYGON_VERTICES vertices.
                        self.holes.push((ring_start - b) as u32);
                    }
                    // A hole before any exterior.
                    _ => out.vertices.truncate(ring_start),
                },
                // `append_ring` already removed it.
                Ordering::Equal => {}
            }
        }
        if let Some(b) = base {
            self.triangulate(b, out.vertices.len(), out);
        }
        Ok(range(start, out.vertices.len()))
    }

    /// Appends one ring, clipped if needed, without duplicate points. Returns the sign of the original ring's area
    /// (its role in an MVT polygon) and whether the appended ring is usable: a ring with fewer than three distinct
    /// points or zero area is removed again, so it never reaches earcut.
    fn append_ring(&mut self, ring: &[[i32; 2]], out: &mut FillBuffers) -> (Ordering, bool) {
        let ring_start = out.vertices.len();
        let (sign, area) = if let Some(area) = push_ring(ring, &mut out.vertices) {
            (area.cmp(&0), area)
        } else {
            // Clipping to a convex box keeps the orientation, but it can shrink the area to nothing.
            let sign = ring_area2(ring).cmp(&0);
            clip::clip_ring(ring, &mut self.clipped, &mut self.clip_tmp);
            // Clipped points always fit.
            (sign, push_ring(&self.clipped, &mut out.vertices).unwrap_or(0))
        };
        let usable = out.vertices.len() - ring_start >= 3 && area != 0;
        if !usable {
            out.vertices.truncate(ring_start);
        }
        (sign, usable)
    }

    /// Triangulates the polygon in `out.vertices[base..end]`, whose holes start at `self.holes`. A polygon that
    /// produces no triangles has its vertices removed again.
    fn triangulate(&mut self, base: usize, end: usize, out: &mut FillBuffers) {
        let FillBuffers { vertices, indices } = out;
        let polygon = &vertices[base..end];
        let before = indices.len();
        // `check_limits` kept every index of this polygon within u32.
        let offset = base as u32;
        if self.holes.is_empty()
            && let Some(orientation) = convex_orientation(polygon)
        {
            // Most tile polygons are small convex buildings: a fan covers them exactly, at a fraction of earcut's
            // cost.
            fan(polygon, orientation, offset, indices);
            return;
        }
        let points = polygon.iter().map(|v| [f64::from(v[0]), f64::from(v[1])]);
        self.earcut.earcut(points, &self.holes, &mut self.triangles);
        indices.reserve(self.triangles.len());
        for t in self.triangles.chunks_exact(3) {
            let [a, b, c] = [t[0], t[1], t[2]];
            // earcut winds triangles consistently for valid polygons, but not always for self-intersecting ones.
            // Fixing each one keeps the documented winding; triangles without area draw nothing and are dropped.
            match cross(polygon[a as usize], polygon[b as usize], polygon[c as usize]).cmp(&0) {
                Ordering::Greater => indices.extend_from_slice(&[offset + a, offset + b, offset + c]),
                Ordering::Less => indices.extend_from_slice(&[offset + a, offset + c, offset + b]),
                Ordering::Equal => {}
            }
        }
        if indices.len() == before {
            vertices.drain(base..end);
        }
    }
}

/// Vertex count at which `u32` indices run out.
const INDEX_LIMIT: usize = u32::MAX as usize;

/// Checks that a buffer of `len` vertices can take more.
fn check_start(len: usize) -> Result<(), GeometryError> {
    if len > INDEX_LIMIT { Err(GeometryError::BufferFull { len, needed: 0 }) } else { Ok(()) }
}

/// Checks the polygon that starts at vertex `base` and runs to the end of `out` against the size limits.
fn check_limits(base: usize, out: &FillBuffers) -> Result<(), GeometryError> {
    let count = out.vertices.len() - base;
    if count > MAX_POLYGON_VERTICES {
        return Err(GeometryError::TooManyVertices { count, max: MAX_POLYGON_VERTICES });
    }
    if out.vertices.len() > INDEX_LIMIT {
        return Err(GeometryError::BufferFull { len: base, needed: count });
    }
    Ok(())
}

fn range(start: usize, end: usize) -> Range<u32> {
    // Callers only pass lengths that were checked against INDEX_LIMIT.
    start as u32..end as u32
}

/// Appends `ring` without consecutive duplicates or repeated closing points and returns twice its signed area,
/// exactly, if every coordinate fits in `i16`. Otherwise appends nothing and returns `None`.
///
/// One pass does all of it, since this runs for every ring of every polygon.
fn push_ring(ring: &[[i32; 2]], vertices: &mut Vec<[i16; 2]>) -> Option<i64> {
    let (Some(&first), Some(&last)) = (ring.first(), ring.last()) else { return Some(0) };
    let start = vertices.len();
    vertices.reserve(ring.len());
    // The cast truncates coordinates that do not fit; those rings are removed again below.
    let convert = |p: [i32; 2]| [p[0] as i16, p[1] as i16];
    let (mut lo, mut hi) = (first[0].min(first[1]), first[0].max(first[1]));
    // Wrapping: the sum is only used when every coordinate fits, and then it cannot overflow.
    let mut sum = area_term(last, first);
    let mut prev = first;
    vertices.push(convert(first));
    for &p in &ring[1..] {
        lo = lo.min(p[0]).min(p[1]);
        hi = hi.max(p[0]).max(p[1]);
        sum = sum.wrapping_add(area_term(prev, p));
        if p != prev {
            vertices.push(convert(p));
        }
        prev = p;
    }
    if !(clip::fits(lo) && clip::fits(hi)) {
        vertices.truncate(start);
        return None;
    }
    while vertices.len() - start >= 2 && vertices.last() == vertices.get(start) {
        vertices.pop();
    }
    Some(sum)
}

/// One term of the surveyor's formula. Exact: the products stay within ±2⁶² and their difference within i64.
#[inline]
fn area_term(a: [i32; 2], b: [i32; 2]) -> i64 {
    i64::from(a[0]) * i64::from(b[1]) - i64::from(b[0]) * i64::from(a[1])
}

/// If `ring` is a convex polygon, the sign of its area; `None` otherwise.
///
/// The ring must have no consecutive duplicate points. It is convex if it turns the same way at every vertex (going
/// straight on is allowed, going back is not) and winds around only once, which shows in its edges changing between
/// rightwards and leftwards at most twice (a pentagram turns one way throughout but changes four times). Exact.
fn convex_orientation(ring: &[[i16; 2]]) -> Option<Ordering> {
    let n = ring.len();
    if n < 3 {
        return None;
    }
    let edge = |i: usize| {
        let (a, b) = (ring[i], ring[if i + 1 == n { 0 } else { i + 1 }]);
        [i32::from(b[0]) - i32::from(a[0]), i32::from(b[1]) - i32::from(a[1])]
    };
    let mut turn = Ordering::Equal;
    let (mut flips_x, mut flips_y) = (0u32, 0u32);
    let mut prev = edge(n - 1);
    let (mut last_x, mut last_y) = (prev[0].signum(), prev[1].signum());
    for i in 0..n {
        let e = edge(i);
        let c = i64::from(prev[0]) * i64::from(e[1]) - i64::from(prev[1]) * i64::from(e[0]);
        match c.cmp(&0) {
            Ordering::Equal => {
                // Straight on is fine; straight back is a spike.
                if i64::from(prev[0]) * i64::from(e[0]) + i64::from(prev[1]) * i64::from(e[1]) < 0 {
                    return None;
                }
            }
            t if turn == Ordering::Equal => turn = t,
            t if t != turn => return None,
            _ => {}
        }
        for (d, last, flips) in [(e[0].signum(), &mut last_x, &mut flips_x), (e[1].signum(), &mut last_y, &mut flips_y)]
        {
            if d != 0 {
                if *last != 0 && d != *last {
                    *flips += 1;
                }
                *last = d;
            }
        }
        prev = e;
    }
    // Once around, every direction changes sign exactly twice.
    (turn != Ordering::Equal && flips_x <= 2 && flips_y <= 2).then_some(turn)
}

/// Triangulates a convex ring as a fan around its first vertex, wound to positive area. Triangles without area
/// (along straight stretches) are skipped.
fn fan(ring: &[[i16; 2]], orientation: Ordering, offset: u32, indices: &mut Vec<u32>) {
    indices.reserve(3 * (ring.len() - 2));
    // Ring positions fit in u32 because the polygon's absolute indices do.
    for i in 1..ring.len() as u32 - 1 {
        let (b, c) = if orientation == Ordering::Greater { (i, i + 1) } else { (i + 1, i) };
        if cross(ring[0], ring[b as usize], ring[c as usize]) > 0 {
            indices.extend_from_slice(&[offset, offset + b, offset + c]);
        }
    }
}

/// Twice the signed area of the triangle `a`, `b`, `c`, exactly.
#[inline]
fn cross(a: [i16; 2], b: [i16; 2], c: [i16; 2]) -> i64 {
    let (ax, ay) = (i64::from(a[0]), i64::from(a[1]));
    (i64::from(b[0]) - ax) * (i64::from(c[1]) - ay) - (i64::from(b[1]) - ay) * (i64::from(c[0]) - ax)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_area_matches_mvt_winding() {
        // Clockwise on screen with y down: exterior, positive.
        assert_eq!(ring_area2(&[[0, 0], [10, 0], [10, 10], [0, 10]]), 200);
        assert_eq!(ring_area2(&[[0, 0], [0, 10], [10, 10], [10, 0]]), -200);
        assert_eq!(ring_area2(&[[0, 0], [10, 0], [10, 10], [0, 10], [0, 0]]), 200);
        assert_eq!(ring_area2(&[]), 0);
        assert_eq!(ring_area2(&[[5, 5]]), 0);
        let huge = [[i32::MIN, i32::MIN], [i32::MAX, i32::MIN], [i32::MAX, i32::MAX], [i32::MIN, i32::MAX]];
        assert_eq!(ring_area2(&huge), 2 * (i128::from(u32::MAX)).pow(2));
    }

    #[test]
    fn push_ring_dedups_and_opens() {
        let mut v = vec![[9, 9]];
        let area = push_ring(&[[0, 0], [0, 0], [4, 0], [4, 4], [4, 4], [0, 0], [0, 0]], &mut v);
        assert_eq!(v, vec![[9, 9], [0, 0], [4, 0], [4, 4]]);
        assert_eq!(area, Some(16));
        v.clear();
        assert_eq!(push_ring(&[[1, 1], [1, 1]], &mut v), Some(0));
        assert_eq!(v, vec![[1, 1]]);
        v.clear();
        assert_eq!(push_ring(&[], &mut v), Some(0));
        assert!(v.is_empty());
        assert_eq!(push_ring(&[[1, 2], [3, 4], [1, 2], [3, 4]], &mut v), Some(0));
        assert_eq!(v, vec![[1, 2], [3, 4], [1, 2], [3, 4]]);
    }

    #[test]
    fn push_ring_rejects_coordinates_beyond_i16() {
        let mut v = vec![[9, 9]];
        assert_eq!(push_ring(&[[0, 0], [32_768, 0], [0, 1]], &mut v), None);
        assert_eq!(push_ring(&[[-32_769, 0], [0, 0], [0, 1]], &mut v), None);
        assert_eq!(push_ring(&[[i32::MIN, i32::MIN], [i32::MAX, i32::MIN], [i32::MAX, i32::MAX]], &mut v), None);
        assert_eq!(v, vec![[9, 9]]);
        let (lo, hi) = (-32_768, 32_767);
        assert_eq!(push_ring(&[[lo, lo], [hi, lo], [0, hi]], &mut v), Some(65_535 * 65_535));
    }

    #[test]
    fn convexity() {
        let convex = |r: &[[i16; 2]]| convex_orientation(r);
        let square = [[0, 0], [10, 0], [10, 10], [0, 10]];
        assert_eq!(convex(&square), Some(Ordering::Greater));
        let mut reversed = square;
        reversed.reverse();
        assert_eq!(convex(&reversed), Some(Ordering::Less));
        // Straight vertices are fine.
        assert_eq!(convex(&[[0, 0], [5, 0], [10, 0], [10, 10], [0, 10]]), Some(Ordering::Greater));
        assert_eq!(convex(&[[0, 0], [10, 0], [5, 5]]), Some(Ordering::Greater));
        // Concave.
        assert_eq!(convex(&[[0, 0], [10, 0], [5, 2], [10, 10], [0, 10]]), None);
        // A spike going straight back.
        assert_eq!(convex(&[[0, 0], [10, 0], [20, 0], [10, 0], [10, 10]]), None);
        // A pentagram turns one way throughout but winds twice.
        let star = [[0, -10], [6, 8], [-9, -3], [9, -3], [-6, 8]];
        assert_eq!(convex(&star), None);
        // A doubled square winds twice as well.
        let twice = [[0, 0], [10, 0], [10, 10], [0, 10], [0, 1], [9, 1], [9, 9], [1, 9]];
        assert_eq!(convex(&twice), None);
        // Collinear and too small.
        assert_eq!(convex(&[[0, 0], [5, 0], [10, 0]]), None);
        assert_eq!(convex(&[[0, 0], [5, 0]]), None);
        // Extremes.
        let (lo, hi) = (i16::MIN, i16::MAX);
        assert_eq!(convex(&[[lo, lo], [hi, lo], [hi, hi], [lo, hi]]), Some(Ordering::Greater));
    }

    #[test]
    fn fan_skips_straight_stretches() {
        let ring = [[0, 0], [5, 0], [10, 0], [10, 10], [0, 10]];
        let mut idx = Vec::new();
        fan(&ring, Ordering::Greater, 7, &mut idx);
        assert_eq!(idx, vec![7, 9, 10, 7, 10, 11]);
        // Reversed, the fan starts at a corner away from the straight stretch: three triangles, all with area.
        idx.clear();
        let mut rev = ring;
        rev.reverse();
        fan(&rev, Ordering::Less, 0, &mut idx);
        assert_eq!(idx, vec![0, 2, 1, 0, 3, 2, 0, 4, 3]);
        let area: i64 =
            idx.chunks_exact(3).map(|t| cross(rev[t[0] as usize], rev[t[1] as usize], rev[t[2] as usize])).sum();
        assert_eq!(area, 200);
    }

    #[test]
    fn cross_is_exact_at_the_extremes() {
        let (lo, hi) = (i16::MIN, i16::MAX);
        assert_eq!(cross([lo, lo], [hi, lo], [lo, hi]), 65_535 * 65_535);
        assert_eq!(cross([lo, lo], [lo, hi], [hi, lo]), -65_535 * 65_535);
        assert_eq!(cross([0, 0], [5, 5], [10, 10]), 0);
    }
}
