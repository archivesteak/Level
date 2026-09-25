//! Fill triangulation: shapes, degenerate input, clipping, and exact coverage.

use std::ops::Range;

use level_geometry::{FillBuffers, FillTessellator, GeometryError, MAX_POLYGON_VERTICES, ring_area2};

use crate::support::check_fill_structure;
use crate::support::raster::ExactGrid;

/// Tessellates `rings` as one polygon into fresh buffers and checks the structural invariants.
pub fn tessellate(rings: &[&[[i32; 2]]]) -> (FillBuffers, Range<u32>) {
    let mut out = FillBuffers::new();
    let range = FillTessellator::new().tessellate(rings, &mut out).expect("tessellates");
    check_fill_structure(&out, &range, 0);
    (out, range)
}

/// Sum of twice the triangle areas, exactly.
pub fn triangle_area2(out: &FillBuffers, indices: &[u32]) -> i64 {
    indices
        .chunks_exact(3)
        .map(|t| {
            let [a, b, c] = [t[0], t[1], t[2]].map(|i| {
                let v = out.vertices[i as usize];
                [i64::from(v[0]), i64::from(v[1])]
            });
            (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
        })
        .sum()
}

/// Rasterises the triangles and the polygon (even-odd over `rings`) on the same exact grid and returns the number
/// of samples where they disagree: covered by no triangle while inside, by one while outside, or by several.
pub fn coverage_mismatches(rings: &[&[[i32; 2]]], out: &FillBuffers, indices: &[u32], max_samples: usize) -> usize {
    let pts = rings.iter().flat_map(|r| r.iter());
    let min = pts.clone().fold([i32::MAX; 2], |m, p| [m[0].min(p[0]), m[1].min(p[1])]);
    let max = pts.fold([i32::MIN; 2], |m, p| [m[0].max(p[0]), m[1].max(p[1])]);
    if min[0] > max[0] {
        return 0;
    }
    let grid = ExactGrid::covering(min, max, max_samples);
    let inside = grid.polygon(rings);
    let counts = grid.triangles(&out.vertices, indices);
    inside.iter().zip(&counts).filter(|&(&i, &c)| c != u16::from(i)).count()
}

/// Asserts that the triangulation covers exactly the polygon: sample by sample, and by exact area.
fn assert_exact(rings: &[&[[i32; 2]]]) -> (FillBuffers, Range<u32>) {
    let (out, range) = tessellate(rings);
    assert_eq!(coverage_mismatches(rings, &out, &out.indices, 1 << 20), 0, "coverage differs from the polygon");
    let expected = ring_area2(rings[0]).abs() - rings[1..].iter().map(|r| ring_area2(r).abs()).sum::<i128>();
    assert_eq!(i128::from(triangle_area2(&out, &out.indices)), expected, "area differs from the polygon");
    (out, range)
}

fn square(x: i32, y: i32, s: i32) -> Vec<[i32; 2]> {
    vec![[x, y], [x + s, y], [x + s, y + s], [x, y + s]]
}

#[test]
fn square_is_two_triangles() {
    let sq = square(0, 0, 100);
    let (out, range) = assert_exact(&[&sq]);
    assert_eq!(range, 0..4);
    assert_eq!(out.vertices, vec![[0, 0], [100, 0], [100, 100], [0, 100]]);
    assert_eq!(out.indices.len(), 6);
}

#[test]
fn closing_point_and_winding_do_not_matter() {
    let open = square(10, 20, 50);
    let mut closed = open.clone();
    closed.push(open[0]);
    let mut reversed = open.clone();
    reversed.reverse();
    let (a, _) = assert_exact(&[&open]);
    let (b, _) = assert_exact(&[&closed]);
    let (c, _) = assert_exact(&[&reversed]);
    assert_eq!(a, b);
    assert_eq!(c.vertices.len(), 4);
    assert_eq!(c.indices.len(), 6);
}

#[test]
fn holes_are_subtracted() {
    let outer = square(0, 0, 300);
    let hole1 = square(20, 20, 50);
    let mut hole2 = square(150, 100, 100);
    hole2.reverse();
    let hole3 = vec![[100, 250], [140, 250], [120, 280]];
    let (out, range) = assert_exact(&[&outer, &hole1, &hole2, &hole3]);
    assert_eq!(range.len(), 4 + 4 + 4 + 3);
    assert_eq!(out.vertices.len(), 15);
}

#[test]
fn concave_shapes() {
    // An L, a comb and a spiral-ish shape.
    let l = vec![[0, 0], [100, 0], [100, 30], [30, 30], [30, 100], [0, 100]];
    assert_exact(&[&l]);
    let mut comb = vec![[0, 0], [200, 0], [200, 100]];
    for k in (0..10).rev() {
        let x = k * 20;
        comb.extend_from_slice(&[[x + 15, 100], [x + 15, 20], [x + 5, 20], [x + 5, 100]]);
    }
    comb.push([0, 100]);
    assert_exact(&[&comb]);
    let spiral = vec![
        [0, 0],
        [100, 0],
        [100, 100],
        [20, 100],
        [20, 40],
        [60, 40],
        [60, 60],
        [40, 60],
        [40, 80],
        [80, 80],
        [80, 20],
        [0, 20],
    ];
    assert_exact(&[&spiral]);
}

#[test]
fn duplicate_points_are_removed() {
    let ring = vec![[0, 0], [0, 0], [100, 0], [100, 0], [100, 0], [100, 100], [0, 100], [0, 100], [0, 0], [0, 0]];
    let (out, range) = assert_exact(&[&ring]);
    assert_eq!(range, 0..4);
    assert_eq!(out.vertices, vec![[0, 0], [100, 0], [100, 100], [0, 100]]);
}

#[test]
fn degenerate_polygons_append_nothing() {
    let collinear = [[0, 0], [10, 0], [20, 0], [5, 0]];
    let two = [[0, 0], [10, 10]];
    let one = [[3, 3]];
    let same = [[3, 3], [3, 3], [3, 3], [3, 3]];
    let spike = [[0, 0], [10, 10], [0, 0]];
    let empty: Vec<[i32; 2]> = Vec::new();
    let mut tess = FillTessellator::new();
    let mut out = FillBuffers::new();
    // Something already in the buffer, so empty ranges are checked at a non-zero offset.
    tess.tessellate(&[&square(0, 0, 10)], &mut out).unwrap();
    let before = out.clone();
    let sq = square(0, 0, 5);
    let cases: Vec<Vec<&[[i32; 2]]>> = vec![
        vec![&collinear[..]],
        vec![&two[..]],
        vec![&one[..]],
        vec![&same[..]],
        vec![&spike[..]],
        vec![&empty[..]],
        vec![],
        vec![&empty[..], &sq[..]],
    ];
    for rings in &cases {
        let range = tess.tessellate(rings, &mut out).unwrap();
        assert_eq!(range, 4..4, "{rings:?}");
        assert_eq!(out, before);
    }
}

#[test]
fn degenerate_holes_are_ignored() {
    let outer = square(0, 0, 100);
    let flat = vec![[10, 10], [50, 10], [90, 10]];
    let tiny = vec![[20, 20], [20, 20]];
    let (out, range) = tessellate(&[&outer, &flat, &tiny]);
    assert_eq!(range, 0..4);
    assert_eq!(triangle_area2(&out, &out.indices), 20_000);
}

#[test]
fn holes_touching_the_exterior() {
    let outer = square(0, 0, 100);
    // Touching at a vertex of the exterior.
    let at_vertex = vec![[0, 0], [30, 50], [50, 30]];
    assert_exact(&[&outer, &at_vertex]);
    // Touching the middle of an exterior edge.
    let on_edge = vec![[50, 0], [60, 40], [40, 40]];
    assert_exact(&[&outer, &on_edge]);
    // Sharing part of an exterior edge.
    let sharing = vec![[0, 20], [0, 60], [40, 60], [40, 20]];
    assert_exact(&[&outer, &sharing]);
    // Two holes touching each other at a vertex.
    let h1 = vec![[20, 20], [50, 20], [50, 50]];
    let h2 = vec![[50, 50], [80, 50], [80, 80]];
    assert_exact(&[&outer, &h1, &h2]);
}

#[test]
fn self_touching_exterior() {
    // Two squares sharing one corner, as one ring.
    let ring = vec![[0, 0], [10, 0], [10, 10], [20, 10], [20, 20], [10, 20], [10, 10], [0, 10]];
    assert_exact(&[&ring]);
}

#[test]
fn invalid_input_does_not_panic() {
    let outer = square(0, 0, 10);
    let cases: Vec<Vec<Vec<[i32; 2]>>> = vec![
        vec![vec![[0, 0], [10, 10], [10, 0], [0, 10]]],                // bow tie
        vec![outer.clone(), vec![[5, 5], [5, 15], [15, 15], [15, 5]]], // hole partly outside
        vec![outer.clone(), vec![[20, 20], [30, 20], [30, 30]]],       // hole fully outside
        vec![square(0, 0, 20), square(2, 2, 10), square(5, 5, 10)],    // overlapping holes
        vec![vec![[0, 0], [10, 0], [10, 5], [30, 5], [10, 5], [10, 10], [0, 10]]], // zero-width antenna
        vec![outer.clone(), outer.clone()],                            // hole equal to the exterior
    ];
    for rings in &cases {
        let refs: Vec<&[[i32; 2]]> = rings.iter().map(Vec::as_slice).collect();
        tessellate(&refs);
    }
}

#[test]
fn coordinates_are_clipped_to_i16() {
    // A huge square with a small hole: the exterior clips to the whole i16 box.
    let outer = square(-50_000, -50_000, 100_000);
    let hole = square(0, 0, 100);
    let (out, _) = tessellate(&[&outer, &hole]);
    let full = 65_535i64 * 65_535 * 2;
    assert_eq!(triangle_area2(&out, &out.indices), full - 2 * 100 * 100);

    // Near the tile, the clipped triangulation is exactly the original polygon.
    let grid = ExactGrid::covering([-200, -200], [300, 300], 1 << 18);
    let inside = grid.polygon(&[&outer, &hole]);
    let counts = grid.triangles(&out.vertices, &out.indices);
    assert!(inside.iter().zip(&counts).all(|(&i, &c)| c == u16::from(i)));

    // A triangle whose long edge never enters the box clips to a square.
    let tri = vec![[0, 0], [100_000, 0], [0, 100_000]];
    let (out, _) = tessellate(&[&tri]);
    assert_eq!(triangle_area2(&out, &out.indices), 32_767 * 32_767 * 2);

    // The full i32 range.
    let huge = vec![[i32::MIN, i32::MIN], [i32::MAX, i32::MIN], [i32::MAX, i32::MAX], [i32::MIN, i32::MAX]];
    let (out, _) = tessellate(&[&huge]);
    assert_eq!(triangle_area2(&out, &out.indices), full);

    // Entirely outside the box.
    let (out, range) = tessellate(&[&square(40_000, 0, 100)]);
    assert!(range.is_empty() && out.vertices.is_empty());
}

#[test]
fn clipped_edges_keep_their_direction() {
    // One edge leaves the box at a slant; inside the tile it must stay on its original line x = 2y.
    let ring = vec![[0, 0], [200_000, 100_000], [0, 100_000]];
    let (out, _) = tessellate(&[&ring]);
    let grid = ExactGrid::covering([0, 0], [4096, 4096], 1 << 18);
    let inside = grid.polygon(&[&ring]);
    let counts = grid.triangles(&out.vertices, &out.indices);
    assert!(inside.iter().zip(&counts).all(|(&i, &c)| c == u16::from(i)));
}

#[test]
fn indices_are_absolute_in_a_shared_buffer() {
    let mut tess = FillTessellator::new();
    let mut out = FillBuffers::new();
    let a = tess.tessellate(&[&square(0, 0, 10)], &mut out).unwrap();
    let first_indices = out.indices.len();
    let b = tess.tessellate(&[&square(100, 100, 10), &square(102, 102, 2)], &mut out).unwrap();
    assert_eq!(a, 0..4);
    assert_eq!(b, 4..12);
    assert!(out.indices[..first_indices].iter().all(|i| a.contains(i)));
    assert!(out.indices[first_indices..].iter().all(|i| b.contains(i)));
    check_fill_structure(&out, &b, first_indices);
    assert_eq!(out.vertex_bytes().len(), 12 * 4);
    assert_eq!(out.index_bytes().len(), out.indices.len() * 4);
}

#[test]
fn multipolygon_groups_rings_by_winding() {
    let ext1 = square(0, 0, 100); // positive area: exterior
    let mut hole1 = square(10, 10, 20);
    hole1.reverse(); // negative: hole of ext1
    let ext2 = square(200, 0, 50);
    let mut hole2 = square(210, 10, 10);
    hole2.reverse();
    let mut orphan = square(500, 500, 10);
    orphan.reverse(); // a hole before any exterior: skipped
    let flat = vec![[0, 0], [5, 0]]; // zero area: skipped
    let rings: Vec<&[[i32; 2]]> = vec![&orphan, &ext1, &hole1, &flat, &ext2, &hole2];
    let mut out = FillBuffers::new();
    let range = FillTessellator::new().tessellate_multipolygon(rings.iter().copied(), &mut out).unwrap();
    assert_eq!(range, 0..16);
    check_fill_structure(&out, &range, 0);
    assert_eq!(triangle_area2(&out, &out.indices), 2 * (100 * 100 - 20 * 20 + 50 * 50 - 10 * 10));
    let kept: Vec<&[[i32; 2]]> = vec![&ext1, &hole1, &ext2, &hole2];
    assert_eq!(coverage_mismatches(&kept, &out, &out.indices, 1 << 20), 0);

    // No exterior at all.
    let mut out = FillBuffers::new();
    let range = FillTessellator::new().tessellate_multipolygon([&orphan[..]], &mut out).unwrap();
    assert!(range.is_empty() && out.vertices.is_empty());
}

#[test]
fn multipolygon_skips_holes_of_a_clipped_away_exterior() {
    let gone = square(40_000, 40_000, 100);
    let mut its_hole = square(40_010, 40_010, 10);
    its_hole.reverse();
    let mut out = FillBuffers::new();
    let range = FillTessellator::new().tessellate_multipolygon([&gone[..], &its_hole], &mut out).unwrap();
    assert!(range.is_empty() && out.vertices.is_empty() && out.indices.is_empty());
}

#[test]
fn too_many_vertices_is_an_error() {
    // A ring with one vertex more than allowed: a staircase, so no point is a duplicate.
    let n = MAX_POLYGON_VERTICES + 1;
    let ring: Vec<[i32; 2]> = (0..n).map(|i| [(i / 2 % 30_000) as i32, (i.div_ceil(2) % 30_000) as i32]).collect();
    let mut out = FillBuffers::new();
    out.vertices.push([7, 7]);
    let err = FillTessellator::new().tessellate(&[&ring], &mut out).unwrap_err();
    assert_eq!(err, GeometryError::TooManyVertices { count: n, max: MAX_POLYGON_VERTICES });
    assert_eq!(out.vertices, vec![[7, 7]], "nothing is appended on error");
    assert!(err.to_string().contains("vertices"));
}
