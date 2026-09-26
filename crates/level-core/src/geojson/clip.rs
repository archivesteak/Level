//! Lines and polygons in projected coordinates, and clipping them to axis-aligned bands.
//!
//! Tiles are cut out of their parent's data one axis at a time: [`clip`] keeps what lies in a band `k1 ≤ x ≤ k2`
//! (or the same in y), and two bands make a tile with its buffer. Clipping keeps every point's importance (see
//! [`simplify`](super::simplify)); the points it adds on the band's edges are always kept.
//!
//! - **Lines** are cut into the pieces inside the band.
//! - **Polygon rings** are clipped with Sutherland–Hodgman against both edges of the band in one pass, which is exact
//!   for a band: a ring stays one ring, and where it leaves the band it runs along the edge until it comes back.
//!   Rings that clipping reduces to nothing are dropped, and a polygon whose exterior ring goes takes its holes with
//!   it.

use std::sync::Arc;

use super::simplify::{ALWAYS, Pt};

/// One line, or one ring of a polygon (closed: its first point repeated at the end).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Part {
    pub points: Vec<Pt>,
    /// The length of the line or the area of the ring, before any clipping: what decides whether it is too small to
    /// show at a zoom level.
    pub size: f64,
    /// For rings: an exterior ring, which starts a polygon (the rings after it, up to the next exterior ring, are its
    /// holes).
    pub exterior: bool,
}

/// The lines or polygons of one feature (one GeoJSON geometry), in projected coordinates.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Shape {
    /// The feature's number in the source's table.
    pub feature: u32,
    /// Polygons, rather than lines.
    pub polygon: bool,
    /// Shared, so tiles that take a shape whole don't copy it.
    pub parts: Arc<[Part]>,
    /// `[min_x, min_y, max_x, max_y]`.
    pub bbox: [f64; 4],
}

impl Shape {
    /// A shape with its bounding box computed.
    pub fn new(feature: u32, polygon: bool, parts: Vec<Part>) -> Self {
        let bbox = bbox(&parts);
        Self { feature, polygon, parts: parts.into(), bbox }
    }

    /// The number of points.
    pub fn point_count(&self) -> usize {
        self.parts.iter().map(|p| p.points.len()).sum()
    }

    /// The shape moved `dx` along x (to another world copy).
    pub fn translated(&self, dx: f64) -> Shape {
        let parts: Vec<Part> = self
            .parts
            .iter()
            .map(|part| Part { points: part.points.iter().map(|p| Pt { x: p.x + dx, ..*p }).collect(), ..*part })
            .collect();
        let [x0, y0, x1, y1] = self.bbox;
        Shape { feature: self.feature, polygon: self.polygon, parts: parts.into(), bbox: [x0 + dx, y0, x1 + dx, y1] }
    }
}

/// The bounding box of the parts' points, `[min_x, min_y, max_x, max_y]` (inverted infinities when there are none).
pub(crate) fn bbox(parts: &[Part]) -> [f64; 4] {
    let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for p in parts.iter().flat_map(|part| &part.points) {
        b = [b[0].min(p.x), b[1].min(p.y), b[2].max(p.x), b[3].max(p.y)];
    }
    b
}

/// Appends to `out` the parts of `shapes` that lie in the band `k1 ≤ coordinate ≤ k2` along `axis` (0: x, 1: y).
/// Shapes wholly inside are shared, not copied.
pub(crate) fn clip(shapes: &[Shape], k1: f64, k2: f64, axis: usize, out: &mut Vec<Shape>) {
    for shape in shapes {
        let (min, max) = (shape.bbox[axis], shape.bbox[axis + 2]);
        if min >= k1 && max <= k2 {
            out.push(shape.clone());
            continue;
        }
        if max < k1 || min > k2 {
            continue;
        }
        let mut parts = Vec::new();
        // Whether the current polygon's exterior ring survived (its holes go with it).
        let mut exterior_kept = false;
        for part in shape.parts.iter() {
            if !shape.polygon {
                clip_line(&part.points, k1, k2, axis, &mut |points| {
                    parts.push(Part { points, size: part.size, exterior: false });
                });
                continue;
            }
            if part.exterior {
                exterior_kept = false;
            } else if !exterior_kept {
                continue;
            }
            if let Some(points) = clip_ring(&part.points, k1, k2, axis) {
                exterior_kept |= part.exterior;
                parts.push(Part { points, size: part.size, exterior: part.exterior });
            }
        }
        if !parts.is_empty() {
            out.push(Shape::new(shape.feature, shape.polygon, parts));
        }
    }
}

/// Where the segment `a`–`b` crosses `k` along `axis`: a point on the band's edge, always kept.
#[inline]
fn intersect(a: &Pt, b: &Pt, k: f64, axis: usize) -> Pt {
    let t = (k - a.at(axis)) / (b.at(axis) - a.at(axis));
    let other = if axis == 0 { a.y + (b.y - a.y) * t } else { a.x + (b.x - a.x) * t };
    // Exactly on the edge, whatever the rounding of `t`.
    if axis == 0 { Pt { x: k, y: other, importance: ALWAYS } } else { Pt { x: other, y: k, importance: ALWAYS } }
}

/// Walks the segments of `points`, emitting what lies in the band `k1..=k2`: the points inside and the crossings of
/// the band's edges. `exit` is called after each crossing that leaves the band.
fn walk(points: &[Pt], k1: f64, k2: f64, axis: usize, out: &mut Vec<Pt>, mut exit: impl FnMut(&mut Vec<Pt>)) {
    for pair in points.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let (ak, bk) = (a.at(axis), b.at(axis));
        if ak < k1 {
            // Before the band: entering it, perhaps crossing it all.
            if bk > k1 {
                out.push(intersect(a, b, k1, axis));
                if bk > k2 {
                    out.push(intersect(a, b, k2, axis));
                    exit(out);
                }
            }
        } else if ak > k2 {
            // Past the band: entering it from the other side.
            if bk < k2 {
                out.push(intersect(a, b, k2, axis));
                if bk < k1 {
                    out.push(intersect(a, b, k1, axis));
                    exit(out);
                }
            }
        } else {
            out.push(*a);
            if bk < k1 {
                out.push(intersect(a, b, k1, axis));
                exit(out);
            } else if bk > k2 {
                out.push(intersect(a, b, k2, axis));
                exit(out);
            }
        }
    }
    if let Some(last) = points.last()
        && (k1..=k2).contains(&last.at(axis))
    {
        out.push(*last);
    }
}

/// Clips a line to the band, calling `emit` with each piece of at least two points.
pub(crate) fn clip_line(points: &[Pt], k1: f64, k2: f64, axis: usize, emit: &mut impl FnMut(Vec<Pt>)) {
    let mut slice = Vec::new();
    walk(points, k1, k2, axis, &mut slice, |slice| {
        let piece = std::mem::take(slice);
        if piece.len() >= 2 {
            emit(piece);
        }
    });
    if slice.len() >= 2 {
        emit(slice);
    }
}

/// Clips a closed ring to the band. `None` if less than a triangle is left.
pub(crate) fn clip_ring(points: &[Pt], k1: f64, k2: f64, axis: usize) -> Option<Vec<Pt>> {
    let mut ring = Vec::with_capacity(points.len() + 4);
    walk(points, k1, k2, axis, &mut ring, |_| {});
    let (&first, &last) = (ring.first()?, ring.last()?);
    if (first.x, first.y) != (last.x, last.y) {
        ring.push(Pt { importance: ALWAYS, ..first });
    }
    (ring.len() >= 4).then_some(ring)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pts(points: &[[f64; 2]]) -> Vec<Pt> {
        points.iter().map(|&[x, y]| Pt::new(x, y)).collect()
    }

    fn xy(points: &[Pt]) -> Vec<[f64; 2]> {
        points.iter().map(|p| [p.x, p.y]).collect()
    }

    fn lines(points: &[[f64; 2]], k1: f64, k2: f64, axis: usize) -> Vec<Vec<[f64; 2]>> {
        let mut out = Vec::new();
        clip_line(&pts(points), k1, k2, axis, &mut |piece| out.push(xy(&piece)));
        out
    }

    #[test]
    fn lines_are_cut_into_the_pieces_inside() {
        // In, out past k2, back in, out before k1.
        let line = [[0.5, 0.0], [1.5, 1.0], [2.5, 2.0], [1.5, 3.0], [0.5, 4.0], [-0.5, 5.0]];
        assert_eq!(
            lines(&line, 0.0, 2.0, 0),
            [vec![[0.5, 0.0], [1.5, 1.0], [2.0, 1.5]], vec![[2.0, 2.5], [1.5, 3.0], [0.5, 4.0], [0.0, 4.5]]]
        );
        // Crossing the whole band in one segment, both ways.
        assert_eq!(lines(&[[-1.0, 0.0], [3.0, 4.0]], 0.0, 2.0, 0), [vec![[0.0, 1.0], [2.0, 3.0]]]);
        assert_eq!(lines(&[[3.0, 4.0], [-1.0, 0.0]], 0.0, 2.0, 0), [vec![[2.0, 3.0], [0.0, 1.0]]]);
        // Along y.
        assert_eq!(lines(&[[0.0, -1.0], [0.0, 1.0]], 0.0, 0.5, 1), [vec![[0.0, 0.0], [0.0, 0.5]]]);
        // Wholly outside, and touching the edge from outside.
        assert!(lines(&[[3.0, 0.0], [4.0, 0.0]], 0.0, 2.0, 0).is_empty());
        assert_eq!(lines(&[[3.0, 0.0], [2.0, 0.0], [3.0, 1.0]], 0.0, 2.0, 0), [vec![[2.0, 0.0], [2.0, 0.0]]]);
        // Added points are always kept; original ones keep their importance.
        let mut line = pts(&[[-1.0, 0.0], [1.0, 0.0], [3.0, 0.0]]);
        line[1].importance = 0.25;
        let mut pieces = Vec::new();
        clip_line(&line, 0.0, 2.0, 0, &mut |piece| pieces.push(piece));
        let importance: Vec<f64> = pieces[0].iter().map(|p| p.importance).collect();
        assert_eq!(importance, [ALWAYS, 0.25, ALWAYS]);
    }

    #[test]
    fn rings_are_clipped_along_the_band_edges() {
        // A diamond across the band 0..1 in x.
        let diamond = pts(&[[0.5, -1.0], [2.0, 0.5], [0.5, 2.0], [-1.0, 0.5], [0.5, -1.0]]);
        let ring = clip_ring(&diamond, 0.0, 1.0, 0).unwrap();
        assert_eq!(
            xy(&ring),
            [
                [0.5, -1.0],
                [1.0, -0.5],
                [1.0, 1.5],
                [0.5, 2.0],
                [0.0, 1.5],
                [0.0, -0.5],
                [0.5, -1.0], // closed
            ]
        );
        // A ring around the band becomes the band's part of it; one beside it vanishes.
        let around = pts(&[[-5.0, 0.0], [5.0, 0.0], [5.0, 1.0], [-5.0, 1.0], [-5.0, 0.0]]);
        assert_eq!(
            xy(&clip_ring(&around, 0.0, 1.0, 0).unwrap()),
            [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0], [0.0, 0.0]]
        );
        let beside = pts(&[[2.0, 0.0], [3.0, 0.0], [3.0, 1.0], [2.0, 0.0]]);
        assert_eq!(clip_ring(&beside, 0.0, 1.0, 0), None);
    }

    #[test]
    fn shapes_are_shared_clipped_or_dropped() {
        let square = |x: f64, exterior: bool| Part {
            points: pts(&[[x, 0.0], [x + 1.0, 0.0], [x + 1.0, 1.0], [x, 1.0], [x, 0.0]]),
            size: 1.0,
            exterior,
        };
        let inside = Shape::new(0, true, vec![square(0.0, true)]);
        let across = Shape::new(1, true, vec![square(0.5, true), square(0.6, false)]);
        let outside = Shape::new(2, true, vec![square(5.0, true)]);
        // The exterior ring vanishes, and its hole must go with it even though the hole is in the band.
        let orphan = Shape::new(3, true, vec![square(5.0, true), square(0.2, false)]);
        let mut out = Vec::new();
        clip(&[inside.clone(), across, outside, orphan], 0.0, 1.0, 0, &mut out);
        assert_eq!(out.len(), 2);
        assert!(Arc::ptr_eq(&out[0].parts, &inside.parts), "shared, not copied");
        assert_eq!(out[1].feature, 1);
        assert_eq!(out[1].parts.len(), 2);
        assert_eq!(out[1].bbox, [0.5, 0.0, 1.0, 1.0]);
        assert!(out[1].parts[0].exterior && !out[1].parts[1].exterior);
        assert_eq!(out[1].parts[0].size, 1.0, "sizes are the original's");

        let moved = inside.translated(-1.0);
        assert_eq!(moved.bbox, [-1.0, 0.0, 0.0, 1.0]);
        assert_eq!(moved.parts[0].points[1].x, 0.0);
        assert_eq!(moved.point_count(), 5);
        assert_eq!(bbox(&[])[0], f64::INFINITY);
    }
}
