//! Geometry command decoding into reusable flat buffers.

use core::iter::FusedIterator;
use core::slice;

use crate::reader::{Reader, zigzag32};
use crate::{Error, GeometryError, Result};

const MOVE_TO: u32 = 1;
const LINE_TO: u32 = 2;
const CLOSE_PATH: u32 = 7;

/// A feature's geometry type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GeomType {
    /// No type, or a type number this decoder does not know. Such features have no decodable geometry.
    #[default]
    Unknown,
    /// One or more points.
    Point,
    /// One or more line strings.
    LineString,
    /// One or more polygons, each with an exterior ring and zero or more holes.
    Polygon,
}

impl GeomType {
    /// Maps the protobuf enum number; unknown numbers become [`GeomType::Unknown`].
    #[inline]
    pub(crate) const fn from_raw(raw: u64) -> Self {
        match raw {
            1 => Self::Point,
            2 => Self::LineString,
            3 => Self::Polygon,
            _ => Self::Unknown,
        }
    }
}

/// A decoded geometry in flat, reusable buffers.
///
/// Fill it with [`Feature::geometry`](crate::Feature::geometry). The buffers keep their capacity across calls, so a
/// worker that reuses one `Geometry` for every feature stops allocating once it has seen the largest one.
///
/// # Layout
///
/// All vertices of the geometry are stored in [`points`](Self::points), in tile units (`0..extent`, plus whatever
/// buffer the encoder added; coordinates can be negative). They are grouped into *parts*:
///
/// | Kind | A part is | Grouping |
/// |---|---|---|
/// | [`Point`](GeomType::Point) | all the points (one part) | – |
/// | [`LineString`](GeomType::LineString) | one line string, at least 2 points | – |
/// | [`Polygon`](GeomType::Polygon) | one ring, at least 3 points | rings grouped into polygons |
/// | [`Unknown`](GeomType::Unknown) | – (always empty) | – |
///
/// [`part_ends`](Self::part_ends) holds each part's exclusive end offset into `points`, and
/// [`polygon_ends`](Self::polygon_ends) each polygon's exclusive end offset into `part_ends`. Both are strictly
/// increasing, and no part or polygon is empty.
///
/// # Rings
///
/// **Rings are open: the first point is not repeated at the end.** A ring of *n* points has *n* edges, the last one
/// running from `ring[n - 1]` back to `ring[0]`. If the encoder wrote the closing point explicitly, it is removed. So
/// hand rings to a triangulator as they are, and have a line tessellator close them itself.
///
/// Rings are grouped by their signed area (the shoelace formula in tile coordinates, y pointing down), as the MVT
/// specification defines:
///
/// - a positive area makes an **exterior ring**, which starts a new polygon (clockwise on screen);
/// - a negative area makes a **hole** of the current polygon;
/// - rings with zero area, and holes that come before any exterior ring, are dropped.
///
/// The area is summed with wrapping `i64` arithmetic, which is exact whenever the ring's true doubled area fits in
/// `i64`: always, for real tiles, whose coordinates stay within a few extents of the tile. Absurd coordinates can
/// only misclassify a ring, never panic.
///
/// # Leniency
///
/// A command with count *n* acts as *n* repetitions of the command, so a count of 0 does nothing. The decoder then
/// repairs what has one obvious meaning and rejects the rest with [`GeometryError`]:
///
/// - Every MoveTo starts a new line or ring, even inside a single MoveTo command with a count above 1. The
///   one-point lines and rings this leaves behind are dropped.
/// - A ring left open by a missing ClosePath is closed by the next MoveTo, or by the end of the stream.
/// - Lines with fewer than 2 points are dropped. A ClosePath in a line string closes it by repeating its first
///   point.
/// - A LineTo or ClosePath with no line or ring to act on (at the start, or after a ClosePath), a LineTo or
///   ClosePath in a Point geometry, an unknown command id, and missing parameters are errors.
/// - Coordinates wrap around on `i32` overflow.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Geometry {
    kind: GeomType,
    points: Vec<[i32; 2]>,
    part_ends: Vec<u32>,
    polygon_ends: Vec<u32>,
}

impl Geometry {
    /// Creates an empty geometry that has not allocated yet.
    #[inline]
    pub const fn new() -> Self {
        Self { kind: GeomType::Unknown, points: Vec::new(), part_ends: Vec::new(), polygon_ends: Vec::new() }
    }

    /// The type of the feature this geometry was decoded from.
    #[inline]
    pub const fn kind(&self) -> GeomType {
        self.kind
    }

    /// Whether the geometry has no points.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// Every vertex, in tile units. For a Point geometry these are the points.
    #[inline]
    pub fn points(&self) -> &[[i32; 2]] {
        &self.points
    }

    /// The exclusive end offset into [`points`](Self::points) of each part (line or ring).
    #[inline]
    pub fn part_ends(&self) -> &[u32] {
        &self.part_ends
    }

    /// The exclusive end offset into [`part_ends`](Self::part_ends) of each polygon. Empty unless the kind is
    /// [`GeomType::Polygon`].
    #[inline]
    pub fn polygon_ends(&self) -> &[u32] {
        &self.polygon_ends
    }

    /// Iterates the parts: the lines of a LineString geometry, or every ring of a Polygon geometry (each polygon's
    /// exterior followed by its holes). A Point geometry has one part holding all its points.
    #[inline]
    pub fn lines(&self) -> Parts<'_> {
        Parts { points: &self.points, ends: self.part_ends.iter(), start: 0 }
    }

    /// Iterates the polygons of a Polygon geometry. Other kinds have none.
    #[inline]
    pub fn polygons(&self) -> Polygons<'_> {
        Polygons { points: &self.points, part_ends: &self.part_ends, ends: self.polygon_ends.iter(), part_start: 0 }
    }

    /// Removes everything but keeps the allocated capacity.
    #[inline]
    pub fn clear(&mut self) {
        self.kind = GeomType::Unknown;
        self.points.clear();
        self.part_ends.clear();
        self.polygon_ends.clear();
    }

    /// Replaces the contents with the decoded command stream `bytes` of a `kind` feature. On error the geometry is
    /// left empty.
    pub(crate) fn decode(&mut self, bytes: &[u8], kind: GeomType) -> Result<()> {
        self.clear();
        self.kind = kind;
        // Offsets are stored as u32. Every point takes at least 2 bytes, so this bounds them.
        if u32::try_from(bytes.len()).is_err() {
            return Err(GeometryError::TooLarge.into());
        }
        let result = match kind {
            GeomType::Point => self.decode_points(bytes),
            GeomType::LineString => self.decode_lines(bytes),
            GeomType::Polygon => self.decode_polygons(bytes),
            GeomType::Unknown => Ok(()),
        };
        if result.is_err() {
            self.points.clear();
            self.part_ends.clear();
            self.polygon_ends.clear();
        }
        result
    }

    fn decode_points(&mut self, bytes: &[u8]) -> Result<()> {
        let mut r = Reader::new(bytes);
        let mut cursor = [0i32; 2];
        self.points.reserve(bytes.len() / 2);
        while !r.is_empty() {
            let (id, count) = command(&mut r)?;
            match id {
                MOVE_TO => {
                    for _ in 0..count {
                        self.points.push(point(&mut r, &mut cursor)?);
                    }
                }
                LINE_TO | CLOSE_PATH if count > 0 => return Err(GeometryError::PathInPointGeometry.into()),
                LINE_TO | CLOSE_PATH => {}
                _ => return Err(unknown_command(id)),
            }
        }
        if !self.points.is_empty() {
            self.part_ends.push(self.points.len() as u32);
        }
        Ok(())
    }

    fn decode_lines(&mut self, bytes: &[u8]) -> Result<()> {
        let mut r = Reader::new(bytes);
        let mut cursor = [0i32; 2];
        // Start of the open line in `points`, if one is open.
        let mut open: Option<usize> = None;
        self.points.reserve(bytes.len() / 2);
        while !r.is_empty() {
            let (id, count) = command(&mut r)?;
            match id {
                MOVE_TO => {
                    for _ in 0..count {
                        let p = point(&mut r, &mut cursor)?;
                        if let Some(start) = open {
                            self.finish_line(start);
                        }
                        open = Some(self.points.len());
                        self.points.push(p);
                    }
                }
                LINE_TO => {
                    if count > 0 && open.is_none() {
                        return Err(GeometryError::LineToWithoutMoveTo.into());
                    }
                    for _ in 0..count {
                        self.points.push(point(&mut r, &mut cursor)?);
                    }
                }
                CLOSE_PATH => {
                    for _ in 0..count {
                        let start = open.take().ok_or(GeometryError::ClosePathWithoutMoveTo)?;
                        if let Some(&first) = self.points.get(start) {
                            self.points.push(first);
                        }
                        self.finish_line(start);
                    }
                }
                _ => return Err(unknown_command(id)),
            }
        }
        if let Some(start) = open {
            self.finish_line(start);
        }
        Ok(())
    }

    /// Ends the line that starts at `start`: keeps it if it has at least two points.
    #[inline]
    fn finish_line(&mut self, start: usize) {
        if self.points.len() - start >= 2 {
            self.part_ends.push(self.points.len() as u32);
        } else {
            self.points.truncate(start);
        }
    }

    fn decode_polygons(&mut self, bytes: &[u8]) -> Result<()> {
        let mut r = Reader::new(bytes);
        let mut cursor = [0i32; 2];
        // Start of the open ring in `points`, if one is open.
        let mut open: Option<usize> = None;
        // Twice the signed area of the open ring, without its closing edge.
        let mut area = 0i64;
        self.points.reserve(bytes.len() / 2);
        while !r.is_empty() {
            let (id, count) = command(&mut r)?;
            match id {
                MOVE_TO => {
                    for _ in 0..count {
                        let p = point(&mut r, &mut cursor)?;
                        if let Some(start) = open {
                            self.finish_ring(start, area);
                        }
                        open = Some(self.points.len());
                        self.points.push(p);
                        area = 0;
                    }
                }
                LINE_TO => {
                    if count > 0 && open.is_none() {
                        return Err(GeometryError::LineToWithoutMoveTo.into());
                    }
                    for _ in 0..count {
                        let prev = cursor;
                        let p = point(&mut r, &mut cursor)?;
                        area = area.wrapping_add(edge_area(prev, p));
                        self.points.push(p);
                    }
                }
                CLOSE_PATH => {
                    for _ in 0..count {
                        let start = open.take().ok_or(GeometryError::ClosePathWithoutMoveTo)?;
                        self.finish_ring(start, area);
                    }
                }
                _ => return Err(unknown_command(id)),
            }
        }
        if let Some(start) = open {
            self.finish_ring(start, area);
        }
        let parts = self.part_ends.len() as u32;
        if parts > self.polygon_ends.last().copied().unwrap_or(0) {
            self.polygon_ends.push(parts);
        }
        Ok(())
    }

    /// Ends the ring that starts at `start`, whose doubled signed area without the closing edge is `area`: removes
    /// an explicit closing point, then keeps it as an exterior ring or a hole, or drops it.
    #[inline]
    fn finish_ring(&mut self, start: usize, area: i64) {
        let (Some(&first), Some(&last)) = (self.points.get(start), self.points.last()) else {
            return;
        };
        let area = area.wrapping_add(edge_area(last, first));
        if last == first && self.points.len() - start > 1 {
            // The closing edge from a repeated first point is empty, so the area is unchanged.
            self.points.pop();
        }
        let end = self.points.len() as u32;
        if area > 0 {
            if !self.part_ends.is_empty() {
                self.polygon_ends.push(self.part_ends.len() as u32);
            }
            self.part_ends.push(end);
        } else if area < 0 && !self.part_ends.is_empty() {
            self.part_ends.push(end);
        } else {
            self.points.truncate(start);
        }
    }
}

/// Reads a command integer, returning its id and count. Command integers are `uint32`: higher bits are dropped.
#[inline(always)]
fn command(r: &mut Reader<'_>) -> Result<(u32, u32)> {
    let cmd = r.varint()? as u32;
    Ok((cmd & 7, cmd >> 3))
}

/// Reads a pair of zigzag parameters and moves the cursor by them.
#[inline(always)]
fn point(r: &mut Reader<'_>, cursor: &mut [i32; 2]) -> Result<[i32; 2]> {
    let dx = r.varint()? as u32;
    let dy = r.varint()? as u32;
    cursor[0] = cursor[0].wrapping_add(zigzag32(dx));
    cursor[1] = cursor[1].wrapping_add(zigzag32(dy));
    Ok(*cursor)
}

/// The trapezoid term of the edge `a → b`: `(a.x + b.x) · (b.y − a.y)`.
///
/// Summed over a closed ring this equals the shoelace sum `Σ a.x · b.y − b.x · a.y` (twice the signed area), since
/// the difference `Σ b.x · b.y − a.x · a.y` telescopes to zero, but it takes one multiplication instead of two. The
/// product can exceed `i64` only for coordinates near ±2^31, so it wraps: the ring's sum is still exact whenever
/// the true doubled area fits in `i64`.
#[inline(always)]
fn edge_area(a: [i32; 2], b: [i32; 2]) -> i64 {
    (i64::from(a[0]) + i64::from(b[0])).wrapping_mul(i64::from(b[1]) - i64::from(a[1]))
}

#[cold]
fn unknown_command(id: u32) -> Error {
    // `id` is `cmd & 7`.
    GeometryError::UnknownCommand(id as u8).into()
}

/// An iterator over consecutive parts of a [`Geometry`]: lines, or rings, as slices of points.
///
/// Returned by [`Geometry::lines`], [`Polygon::rings`] and [`Polygon::holes`].
#[derive(Debug, Clone)]
pub struct Parts<'g> {
    points: &'g [[i32; 2]],
    ends: slice::Iter<'g, u32>,
    start: usize,
}

impl<'g> Iterator for Parts<'g> {
    type Item = &'g [[i32; 2]];

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let end = *self.ends.next()? as usize;
        let part = self.points.get(self.start..end).unwrap_or_default();
        self.start = end;
        Some(part)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.ends.size_hint()
    }
}

impl ExactSizeIterator for Parts<'_> {}

impl FusedIterator for Parts<'_> {}

/// An iterator over the polygons of a [`Geometry`], returned by [`Geometry::polygons`].
#[derive(Debug, Clone)]
pub struct Polygons<'g> {
    points: &'g [[i32; 2]],
    part_ends: &'g [u32],
    ends: slice::Iter<'g, u32>,
    part_start: usize,
}

impl<'g> Iterator for Polygons<'g> {
    type Item = Polygon<'g>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let end = *self.ends.next()? as usize;
        let start = match self.part_start.checked_sub(1) {
            Some(prev) => self.part_ends.get(prev).copied().unwrap_or(0),
            None => 0,
        };
        let ring_ends = self.part_ends.get(self.part_start..end).unwrap_or_default();
        self.part_start = end;
        Some(Polygon { points: self.points, ring_ends, start })
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.ends.size_hint()
    }
}

impl ExactSizeIterator for Polygons<'_> {}

impl FusedIterator for Polygons<'_> {}

/// One polygon of a [`Geometry`]: an exterior ring followed by zero or more holes.
///
/// Its rings are stored back to back, so [`points`](Self::points) and [`hole_starts`](Self::hole_starts) are exactly
/// the vertex array and hole indices that earcut-style triangulators take. Rings are open (see [`Geometry`]).
#[derive(Debug, Clone, Copy)]
pub struct Polygon<'g> {
    /// All the geometry's points.
    points: &'g [[i32; 2]],
    /// This polygon's ring end offsets into `points`. Never empty.
    ring_ends: &'g [u32],
    /// Offset of this polygon's first point in `points`.
    start: u32,
}

impl<'g> Polygon<'g> {
    /// The exterior ring.
    #[inline]
    pub fn exterior(&self) -> &'g [[i32; 2]] {
        let end = self.ring_ends.first().map_or(self.start, |&end| end);
        self.points.get(self.start as usize..end as usize).unwrap_or_default()
    }

    /// The holes, in stream order.
    #[inline]
    pub fn holes(&self) -> Parts<'g> {
        match self.ring_ends.split_first() {
            Some((&first_end, rest)) => Parts { points: self.points, ends: rest.iter(), start: first_end as usize },
            None => Parts { points: self.points, ends: [].iter(), start: 0 },
        }
    }

    /// Every ring: the exterior first, then the holes.
    #[inline]
    pub fn rings(&self) -> Parts<'g> {
        Parts { points: self.points, ends: self.ring_ends.iter(), start: self.start as usize }
    }

    /// The number of rings, including the exterior.
    #[inline]
    pub const fn ring_count(&self) -> usize {
        self.ring_ends.len()
    }

    /// The vertices of every ring, back to back: the exterior's, then each hole's.
    #[inline]
    pub fn points(&self) -> &'g [[i32; 2]] {
        let end = self.ring_ends.last().map_or(self.start, |&end| end);
        self.points.get(self.start as usize..end as usize).unwrap_or_default()
    }

    /// Where each hole starts in [`points`](Self::points): earcut's `hole_indices`.
    #[inline]
    pub fn hole_starts(&self) -> impl ExactSizeIterator<Item = u32> + use<'g> {
        let start = self.start;
        let holes = self.ring_ends.split_last().map_or(&[][..], |(_, init)| init);
        holes.iter().map(move |&end| end.saturating_sub(start))
    }
}

impl<'g> IntoIterator for Polygon<'g> {
    type Item = &'g [[i32; 2]];
    type IntoIter = Parts<'g>;

    /// Iterates the rings, exterior first.
    #[inline]
    fn into_iter(self) -> Parts<'g> {
        self.rings()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{C, cmd, encode, pack, put_varint, zz};

    type Ring = Vec<[i32; 2]>;

    fn decode(kind: GeomType, stream: &[u32]) -> Result<Geometry> {
        let mut g = Geometry::new();
        g.decode(&pack(stream), kind)?;
        check_invariants(&g);
        Ok(g)
    }

    fn check_invariants(g: &Geometry) {
        let mut prev = 0;
        for &end in g.part_ends() {
            assert!(end > prev, "empty or unordered part");
            prev = end;
        }
        assert_eq!(prev as usize, g.points().len(), "parts must cover every point");
        let mut prev = 0;
        for &end in g.polygon_ends() {
            assert!(end > prev, "empty or unordered polygon");
            prev = end;
        }
        if g.kind() == GeomType::Polygon {
            assert_eq!(prev as usize, g.part_ends().len(), "polygons must cover every ring");
        } else {
            assert!(g.polygon_ends().is_empty());
        }
    }

    fn lines(g: &Geometry) -> Vec<Ring> {
        g.lines().map(<[_]>::to_vec).collect()
    }

    fn polygons(g: &Geometry) -> Vec<Vec<Ring>> {
        g.polygons().map(|p| p.rings().map(<[_]>::to_vec).collect()).collect()
    }

    /// Clockwise on screen (y down): positive area, an exterior ring.
    const SQUARE: [[i32; 2]; 4] = [[0, 0], [10, 0], [10, 10], [0, 10]];
    /// Counter-clockwise on screen: negative area, a hole.
    const HOLE: [[i32; 2]; 4] = [[2, 2], [2, 8], [8, 8], [8, 2]];

    /// MoveTo, LineTo, ClosePath.
    fn ring(points: &[[i32; 2]]) -> Vec<C<'_>> {
        vec![C::M(&points[..1]), C::L(&points[1..]), C::Z]
    }

    /// Several rings in one stream.
    fn rings(rings: &[&[[i32; 2]]]) -> Vec<u32> {
        encode(&rings.iter().flat_map(|r| ring(r)).collect::<Vec<_>>())
    }

    #[test]
    fn points() {
        let g = decode(GeomType::Point, &encode(&[C::M(&[[5, 7]])])).unwrap();
        assert_eq!(g.kind(), GeomType::Point);
        assert_eq!(g.points(), &[[5, 7]]);
        assert_eq!(lines(&g), vec![vec![[5, 7]]]);

        let g = decode(GeomType::Point, &encode(&[C::M(&[[5, 7], [3, 1], [-2, 4]])])).unwrap();
        assert_eq!(g.points(), &[[5, 7], [3, 1], [-2, 4]]);
        // Several MoveTo commands are accepted, and zero-count path commands do nothing.
        let stream = encode(&[C::M(&[[1, 1]]), C::Raw(cmd(2, 0)), C::Raw(cmd(7, 0)), C::M(&[[2, 2]])]);
        assert_eq!(decode(GeomType::Point, &stream).unwrap().points(), &[[1, 1], [2, 2]]);

        let g = decode(GeomType::Point, &[]).unwrap();
        assert!(g.is_empty());
        assert_eq!(g.lines().len(), 0);
    }

    #[test]
    fn paths_in_points_are_errors() {
        let e = Err(Error::Geometry(GeometryError::PathInPointGeometry));
        assert_eq!(decode(GeomType::Point, &encode(&[C::M(&[[1, 1]]), C::L(&[[2, 2]])])), e);
        assert_eq!(decode(GeomType::Point, &encode(&[C::M(&[[1, 1]]), C::Z])), e);
    }

    #[test]
    fn line_strings() {
        let a = [[0, 0], [10, 0], [10, 10]];
        let b = [[20, 20], [15, 25]];
        let g = decode(GeomType::LineString, &encode(&[C::M(&a[..1]), C::L(&a[1..])])).unwrap();
        assert_eq!(lines(&g), vec![a.to_vec()]);
        let stream = encode(&[C::M(&a[..1]), C::L(&a[1..]), C::M(&b[..1]), C::L(&b[1..])]);
        let g = decode(GeomType::LineString, &stream).unwrap();
        assert_eq!(lines(&g), vec![a.to_vec(), b.to_vec()]);
        assert_eq!(g.polygons().len(), 0);
    }

    #[test]
    fn degenerate_lines_are_dropped() {
        // A MoveTo with count 2 starts two lines; the first has one point.
        let stream = encode(&[C::M(&[[1, 1], [5, 5]]), C::L(&[[6, 6]])]);
        assert_eq!(lines(&decode(GeomType::LineString, &stream).unwrap()), vec![vec![[5, 5], [6, 6]]]);
        // A lone MoveTo, at the start and at the end.
        let stream = encode(&[C::M(&[[1, 1]]), C::M(&[[2, 2]]), C::L(&[[3, 3]]), C::M(&[[9, 9]])]);
        assert_eq!(lines(&decode(GeomType::LineString, &stream).unwrap()), vec![vec![[2, 2], [3, 3]]]);
        // Zero-length but two-point lines are kept.
        let stream = encode(&[C::M(&[[1, 1]]), C::L(&[[1, 1]])]);
        assert_eq!(lines(&decode(GeomType::LineString, &stream).unwrap()), vec![vec![[1, 1], [1, 1]]]);
    }

    #[test]
    fn close_path_closes_a_line() {
        let stream = encode(&[C::M(&[[0, 0]]), C::L(&[[4, 0], [4, 4]]), C::Z, C::M(&[[9, 9]]), C::L(&[[8, 8]])]);
        let g = decode(GeomType::LineString, &stream).unwrap();
        assert_eq!(lines(&g), vec![vec![[0, 0], [4, 0], [4, 4], [0, 0]], vec![[9, 9], [8, 8]]]);
    }

    #[test]
    fn line_command_errors() {
        let line_to = Err(Error::Geometry(GeometryError::LineToWithoutMoveTo));
        let close = Err(Error::Geometry(GeometryError::ClosePathWithoutMoveTo));
        assert_eq!(decode(GeomType::LineString, &encode(&[C::L(&[[1, 1]])])), line_to);
        assert_eq!(decode(GeomType::LineString, &encode(&[C::Z])), close);
        let stream = encode(&[C::M(&[[0, 0]]), C::L(&[[1, 1]]), C::Z, C::L(&[[2, 2]])]);
        assert_eq!(decode(GeomType::LineString, &stream), line_to);
        // Zero counts do nothing, even with nothing to act on.
        let stream = encode(&[C::Raw(cmd(2, 0)), C::Raw(cmd(7, 0)), C::M(&[[0, 0]]), C::L(&[[1, 1]])]);
        assert_eq!(lines(&decode(GeomType::LineString, &stream).unwrap()), vec![vec![[0, 0], [1, 1]]]);
    }

    #[test]
    fn polygon_with_hole() {
        let g = decode(GeomType::Polygon, &rings(&[&SQUARE, &HOLE])).unwrap();
        assert_eq!(polygons(&g), vec![vec![SQUARE.to_vec(), HOLE.to_vec()]]);

        let polygon = g.polygons().next().unwrap();
        assert_eq!(polygon.exterior(), &SQUARE);
        assert_eq!(polygon.holes().collect::<Vec<_>>(), vec![&HOLE[..]]);
        assert_eq!(polygon.ring_count(), 2);
        assert_eq!(polygon.points(), [SQUARE, HOLE].concat());
        assert_eq!(polygon.hole_starts().collect::<Vec<_>>(), vec![4]);
        assert_eq!(polygon.into_iter().len(), 2);
        // `lines` gives every ring, flat.
        assert_eq!(lines(&g), vec![SQUARE.to_vec(), HOLE.to_vec()]);
    }

    #[test]
    fn polygon_without_holes() {
        let g = decode(GeomType::Polygon, &rings(&[&SQUARE])).unwrap();
        let polygon = g.polygons().next().unwrap();
        assert_eq!(polygon.holes().len(), 0);
        assert_eq!(polygon.hole_starts().len(), 0);
        assert_eq!(polygon.points(), &SQUARE);
    }

    #[test]
    fn multipolygon() {
        let far: Vec<[i32; 2]> = SQUARE.iter().map(|p| [p[0] + 100, p[1]]).collect();
        let far_hole: Vec<[i32; 2]> = HOLE.iter().map(|p| [p[0] + 100, p[1]]).collect();
        let g = decode(GeomType::Polygon, &rings(&[&SQUARE, &far, &far_hole, &HOLE])).unwrap();
        // A hole belongs to the latest exterior, wherever it lies.
        assert_eq!(polygons(&g), vec![vec![SQUARE.to_vec()], vec![far.clone(), far_hole.clone(), HOLE.to_vec()]]);
        let second = g.polygons().nth(1).unwrap();
        assert_eq!(second.exterior(), &far[..]);
        assert_eq!(second.points(), [&far[..], &far_hole, &HOLE].concat());
        assert_eq!(second.hole_starts().collect::<Vec<_>>(), vec![4, 8]);
        assert_eq!(g.polygons().len(), 2);
        assert_eq!(g.polygon_ends(), &[1, 4]);
        assert_eq!(g.part_ends(), &[4, 8, 12, 16]);
    }

    #[test]
    fn rings_are_grouped_by_area() {
        // A hole before any exterior, a zero-area ring (collinear), a two-point ring, then a one-point ring.
        let collinear = [[0, 0], [5, 5], [10, 10]];
        let stream = rings(&[&HOLE, &collinear, &[[0, 0], [5, 5]], &SQUARE, &[[3, 3], [3, 3], [3, 3]]]);
        let g = decode(GeomType::Polygon, &stream).unwrap();
        assert_eq!(polygons(&g), vec![vec![SQUARE.to_vec()]]);
    }

    #[test]
    fn only_dropped_rings_leave_an_empty_geometry() {
        let g = decode(GeomType::Polygon, &rings(&[&HOLE])).unwrap();
        assert!(g.is_empty());
        assert_eq!(g.polygons().len(), 0);
        assert_eq!(g.kind(), GeomType::Polygon);
    }

    #[test]
    fn explicit_closing_point_is_removed() {
        let mut closed = SQUARE.to_vec();
        closed.push(SQUARE[0]);
        let g = decode(GeomType::Polygon, &rings(&[&closed])).unwrap();
        assert_eq!(polygons(&g), vec![vec![SQUARE.to_vec()]]);
    }

    #[test]
    fn unclosed_rings_are_closed() {
        // No ClosePath before the next MoveTo, nor at the end.
        let stream = encode(&[C::M(&SQUARE[..1]), C::L(&SQUARE[1..]), C::M(&HOLE[..1]), C::L(&HOLE[1..])]);
        let g = decode(GeomType::Polygon, &stream).unwrap();
        assert_eq!(polygons(&g), vec![vec![SQUARE.to_vec(), HOLE.to_vec()]]);
    }

    #[test]
    fn close_path_without_ring_is_an_error() {
        let close = Err(Error::Geometry(GeometryError::ClosePathWithoutMoveTo));
        // At the start.
        assert_eq!(decode(GeomType::Polygon, &encode(&[C::Z])), close);
        // Twice in a row.
        let mut commands = ring(&SQUARE);
        commands.push(C::Z);
        assert_eq!(decode(GeomType::Polygon, &encode(&commands)), close);
        // A count of 2 closes twice; a count of 0 does nothing.
        let stream = encode(&[C::M(&SQUARE[..1]), C::L(&SQUARE[1..]), C::Raw(cmd(7, 2))]);
        assert_eq!(decode(GeomType::Polygon, &stream), close);
        let stream = encode(&[C::Raw(cmd(7, 0)), C::M(&SQUARE[..1]), C::L(&SQUARE[1..]), C::Raw(cmd(7, 0))]);
        assert_eq!(polygons(&decode(GeomType::Polygon, &stream).unwrap()), vec![vec![SQUARE.to_vec()]]);
    }

    #[test]
    fn move_to_counts_other_than_one_in_polygons() {
        // Count 2: the first point is a one-point ring with zero area, and is dropped.
        let stream = encode(&[C::M(&[[50, 50], SQUARE[0]]), C::L(&SQUARE[1..]), C::Z]);
        assert_eq!(polygons(&decode(GeomType::Polygon, &stream).unwrap()), vec![vec![SQUARE.to_vec()]]);
        // Count 3 on the second ring: two dropped one-point rings, then the hole.
        let mut commands = ring(&SQUARE);
        commands.extend([C::M(&[[1, 1], [9, 9], HOLE[0]]), C::L(&HOLE[1..]), C::Z]);
        assert_eq!(
            polygons(&decode(GeomType::Polygon, &encode(&commands)).unwrap()),
            vec![vec![SQUARE.to_vec(), HOLE.to_vec()]]
        );
        // Count 0 does nothing, so the LineTo has no ring to extend.
        let stream = encode(&[C::Raw(cmd(1, 0)), C::L(&SQUARE[1..]), C::Z]);
        assert_eq!(decode(GeomType::Polygon, &stream), Err(Error::Geometry(GeometryError::LineToWithoutMoveTo)));
        // Count 0 inside a ring leaves it open.
        let stream = encode(&[C::M(&SQUARE[..1]), C::Raw(cmd(1, 0)), C::L(&SQUARE[1..]), C::Z]);
        assert_eq!(polygons(&decode(GeomType::Polygon, &stream).unwrap()), vec![vec![SQUARE.to_vec()]]);
    }

    #[test]
    fn line_to_after_close_path_is_an_error() {
        let mut commands = ring(&SQUARE);
        commands.push(C::L(&[[1, 1]]));
        assert_eq!(decode(GeomType::Polygon, &encode(&commands)), Err(GeometryError::LineToWithoutMoveTo.into()));
    }

    #[test]
    fn unknown_commands() {
        for id in [0, 3, 4, 5, 6] {
            let stream = encode(&[C::M(&[[1, 1]]), C::Raw(cmd(id, 1))]);
            let unknown = Err(Error::Geometry(GeometryError::UnknownCommand(id as u8)));
            for kind in [GeomType::Point, GeomType::LineString, GeomType::Polygon] {
                assert_eq!(decode(kind, &stream), unknown);
            }
        }
    }

    #[test]
    fn truncated_parameters() {
        // A missing y, a missing point, and an absurd count with no data.
        for tail in [vec![cmd(1, 1), zz(3)], vec![cmd(1, 2), zz(3), zz(4)], vec![cmd(2, (1 << 29) - 1)]] {
            for kind in [GeomType::Point, GeomType::LineString, GeomType::Polygon] {
                let mut stream = encode(&[C::M(&[[0, 0]])]);
                stream.extend(&tail);
                if kind == GeomType::Point && tail[0] & 7 == 2 {
                    continue;
                }
                assert_eq!(decode(kind, &stream), Err(Error::UnexpectedEof), "{kind:?} {tail:?}");
            }
        }
        // A truncated varint.
        let mut g = Geometry::new();
        assert_eq!(g.decode(&[0x09, 0x80], GeomType::Point), Err(Error::UnexpectedEof));
        assert_eq!(g.decode(&[0x89], GeomType::Point), Err(Error::UnexpectedEof));
    }

    #[test]
    fn errors_leave_the_geometry_empty() {
        let mut g = Geometry::new();
        let mut stream = rings(&[&SQUARE]);
        stream.push(cmd(5, 1));
        assert!(g.decode(&pack(&stream), GeomType::Polygon).is_err());
        assert!(g.is_empty());
        assert!(g.part_ends().is_empty() && g.polygon_ends().is_empty());
        assert_eq!(g.kind(), GeomType::Polygon);
    }

    #[test]
    fn zigzag_extremes() {
        // Deltas of i32::MAX and i32::MIN, then a wrap-around past both ends.
        let stream = [cmd(1, 1), zz(i32::MAX), zz(i32::MIN), cmd(2, 1), zz(1), zz(-1)];
        let g = decode(GeomType::LineString, &stream).unwrap();
        assert_eq!(g.points(), &[[i32::MAX, i32::MIN], [i32::MIN, i32::MAX]]);
        // The largest parameter values.
        let stream = [cmd(1, 1), u32::MAX, u32::MAX - 1];
        assert_eq!(decode(GeomType::Point, &stream).unwrap().points(), &[[i32::MIN, i32::MAX]]);
        // Parameters wider than 32 bits keep their low 32 bits, like protobuf uint32.
        let mut bytes = pack(&[cmd(1, 1)]);
        put_varint(&mut bytes, (1 << 40) | 4);
        put_varint(&mut bytes, u64::MAX);
        let mut g = Geometry::new();
        g.decode(&bytes, GeomType::Point).unwrap();
        assert_eq!(g.points(), &[[2, i32::MIN]]);
        // So do command integers.
        let mut bytes = Vec::new();
        put_varint(&mut bytes, (1 << 35) | u64::from(cmd(1, 1)));
        bytes.extend(pack(&[zz(3), zz(4)]));
        g.decode(&bytes, GeomType::Point).unwrap();
        assert_eq!(g.points(), &[[3, 4]]);
    }

    #[test]
    fn huge_coordinates_never_panic() {
        // Rings spanning the whole i32 range: the area may wrap, but nothing panics.
        let big = [[i32::MIN, i32::MIN], [i32::MAX, i32::MIN], [i32::MAX, i32::MAX], [i32::MIN, i32::MAX]];
        let g = decode(GeomType::Polygon, &rings(&[&big, &[[i32::MAX, 0], [i32::MIN, 0], [0, i32::MAX]]])).unwrap();
        assert!(g.points().len() <= 7);
        // Rings far beyond any real tile are still exact.
        let m = 1 << 20;
        let square = [[-m, -m], [m, -m], [m, m], [-m, m]];
        let g = decode(GeomType::Polygon, &rings(&[&square])).unwrap();
        assert_eq!(polygons(&g), vec![vec![square.to_vec()]]);
    }

    #[test]
    fn unknown_kind_is_empty() {
        let g = decode(GeomType::Unknown, &rings(&[&SQUARE])).unwrap();
        assert!(g.is_empty());
        assert_eq!(g.kind(), GeomType::Unknown);
        // Even an invalid stream: it is not read.
        assert_eq!(decode(GeomType::Unknown, &[cmd(5, 1)]).map(|g| g.is_empty()), Ok(true));
    }

    #[test]
    fn reuse_keeps_capacity() {
        let mut g = Geometry::new();
        g.decode(&pack(&rings(&[&SQUARE, &HOLE])), GeomType::Polygon).unwrap();
        let capacity = g.points.capacity();
        g.decode(&pack(&encode(&[C::M(&[[1, 2]])])), GeomType::Point).unwrap();
        assert_eq!(g.kind(), GeomType::Point);
        assert_eq!(g.points(), &[[1, 2]]);
        assert!(g.polygon_ends().is_empty());
        assert!(g.points.capacity() >= capacity);
        g.clear();
        assert!(g.is_empty());
        assert_eq!(g.kind(), GeomType::Unknown);
    }

    #[test]
    fn geom_type_from_raw() {
        assert_eq!(GeomType::from_raw(0), GeomType::Unknown);
        assert_eq!(GeomType::from_raw(1), GeomType::Point);
        assert_eq!(GeomType::from_raw(2), GeomType::LineString);
        assert_eq!(GeomType::from_raw(3), GeomType::Polygon);
        assert_eq!(GeomType::from_raw(4), GeomType::Unknown);
        assert_eq!(GeomType::from_raw(u64::MAX), GeomType::Unknown);
    }
}
