//! Line extrusion: vertex and index counts, invariants, degenerate input, and coverage checked with a CPU
//! rasteriser against the reference stroke.

use std::f64::consts::PI;
use std::ops::Range;

use level_geometry::{
    EXTRUDE_SCALE, LineBuffers, LineCap, LineJoin, LineStyle, LineTessellator, LineVertex, MAX_MITER_LIMIT,
};

use crate::support::check_line_structure;
use crate::support::stroke::{LineReport, Reference, check_line, extruded, seg_dist};

/// Half-width for the rasterised checks, in tile units.
const HW: f64 = 40.0;
/// Tolerance of the rasterised checks: extrusions are quantised to 1/63 and round fans are polygons.
const TOL: f64 = 0.04 * HW;

const JOINS: [LineJoin; 3] = [LineJoin::Miter, LineJoin::Bevel, LineJoin::Round];
const CAPS: [LineCap; 3] = [LineCap::Butt, LineCap::Square, LineCap::Round];

/// Every join and cap combination.
fn styles() -> impl Iterator<Item = LineStyle> {
    JOINS.into_iter().flat_map(|j| CAPS.into_iter().map(move |c| LineStyle::new(j, c)))
}

/// The longest extrusion a style may produce, in half-widths.
pub fn reach(style: &LineStyle) -> f64 {
    let mut r: f64 = 1.0;
    if style.join == LineJoin::Miter {
        r = r.max(f64::from(style.effective_miter_limit()));
    }
    if style.cap == LineCap::Square {
        r = r.max(std::f64::consts::SQRT_2);
    }
    // Rounding to the nearest 1/63 can lengthen a unit vector by up to half a step diagonally.
    r + 0.75 / 63.0
}

/// Tessellates one line into fresh buffers and checks the structural invariants.
fn tessellate(points: &[[i32; 2]], closed: bool, style: &LineStyle) -> (LineBuffers, Range<u32>) {
    let mut out = LineBuffers::new();
    let range = LineTessellator::new().tessellate(points, closed, style, &mut out);
    check_line_structure(&out, &range, 0, reach(style));
    (out, range)
}

/// Tessellates and compares the rasterised coverage with the reference stroke.
fn raster(points: &[[i32; 2]], closed: bool, style: &LineStyle, hw: f64, step: f64) -> LineReport {
    let (out, _) = tessellate(points, closed, style);
    check_line(points, closed, style, &out, &out.indices, hw, step, 0.04 * hw)
}

/// Sample spacing of the rasterised checks, in tile units (a fortieth of the half-width).
const STEP: f64 = 1.0;

fn assert_clean(points: &[[i32; 2]], closed: bool, style: &LineStyle) -> LineReport {
    let report = raster(points, closed, style, HW, STEP);
    assert!(report.is_clean(), "{style:?} closed={closed} {points:?}: {report:?}");
    report
}

fn counts(points: &[[i32; 2]], closed: bool, join: LineJoin, cap: LineCap) -> (usize, usize) {
    let (out, _) = tessellate(points, closed, &LineStyle::new(join, cap));
    (out.vertices.len(), out.indices.len())
}

#[test]
fn vertex_is_twelve_bytes() {
    assert_eq!(size_of::<LineVertex>(), 12);
    assert_eq!(LineVertex::SIZE, 12);
    assert_eq!(align_of::<LineVertex>(), 4);
    let v = LineVertex { pos: [1, -2], extrude: [3, -4], side: -1, flags: 5, dist: 1.5 };
    let bytes = bytemuck::bytes_of(&v);
    assert_eq!(&bytes[0..4], &[1, 0, 0xfe, 0xff]);
    assert_eq!(&bytes[4..8], &[3, 0xfc, 0xff, 5]);
    assert_eq!(&bytes[8..12], &1.5f32.to_le_bytes());
}

#[test]
fn counts_for_one_segment() {
    let seg = [[0, 0], [100, 0]];
    for join in JOINS {
        assert_eq!(counts(&seg, false, join, LineCap::Butt), (4, 6));
        assert_eq!(counts(&seg, false, join, LineCap::Square), (4, 6));
        // Each round cap: a centre, 7 rim vertices and a copy of the far corner; 8 triangles.
        assert_eq!(counts(&seg, false, join, LineCap::Round), (4 + 2 * 9, 6 + 2 * 8 * 3));
    }
}

#[test]
fn counts_for_an_l_turn() {
    let l = [[0, 0], [100, 0], [100, 100]];
    assert_eq!(counts(&l, false, LineJoin::Miter, LineCap::Butt), (8 + 2, 12 + 6));
    assert_eq!(counts(&l, false, LineJoin::Bevel, LineCap::Butt), (8 + 1, 12 + 3));
    // A quarter turn is 4 steps of π/8: centre plus 3 rim vertices.
    assert_eq!(counts(&l, false, LineJoin::Round, LineCap::Butt), (8 + 4, 12 + 12));
    // Turning the other way gives the same counts.
    let r = [[0, 0], [100, 0], [100, -100]];
    assert_eq!(counts(&r, false, LineJoin::Miter, LineCap::Butt), (10, 18));
    assert_eq!(counts(&r, false, LineJoin::Round, LineCap::Butt), (12, 24));
}

#[test]
fn counts_for_a_closed_square() {
    let sq = [[0, 0], [100, 0], [100, 100], [0, 100]];
    // 4 segments, 4 joins, and a copy of the first vertex for the closing join.
    assert_eq!(counts(&sq, true, LineJoin::Miter, LineCap::Round), (16 + 4 * 2 + 1, 24 + 4 * 6));
    assert_eq!(counts(&sq, true, LineJoin::Bevel, LineCap::Round), (16 + 4 + 1, 24 + 4 * 3));
    assert_eq!(counts(&sq, true, LineJoin::Round, LineCap::Round), (16 + 4 * 4 + 1, 24 + 4 * 12));
    // An explicit closing point changes nothing.
    let mut closed = sq.to_vec();
    closed.push(sq[0]);
    for join in JOINS {
        let style = LineStyle::new(join, LineCap::Butt);
        assert_eq!(tessellate(&closed, true, &style).0, tessellate(&sq, true, &style).0);
    }
}

#[test]
fn straight_segments_have_unit_normals() {
    for deg in 0..360 {
        let a = f64::from(deg) * PI / 180.0;
        let (dx, dy) = ((1000.0 * a.cos()).round() as i32, (1000.0 * a.sin()).round() as i32);
        let (out, _) = tessellate(&[[0, 0], [dx, dy]], false, &LineStyle::default());
        let len = f64::from(dx).hypot(f64::from(dy));
        for v in &out.vertices {
            let e = [f64::from(v.extrude[0]), f64::from(v.extrude[1])];
            let el = e[0].hypot(e[1]);
            assert!((el / f64::from(EXTRUDE_SCALE) - 1.0).abs() < 0.012, "{deg}°: |{:?}| = {el}", v.extrude);
            // Perpendicular to the segment within the quantisation.
            let cos = (e[0] * f64::from(dx) + e[1] * f64::from(dy)) / (el * len);
            assert!(cos.abs() < 0.012, "{deg}°: extrusion {:?} not perpendicular", v.extrude);
            // +1 is the side of (-dy, dx).
            let n = [-f64::from(dy), f64::from(dx)];
            assert_eq!(f64::from(v.side), (e[0] * n[0] + e[1] * n[1]).signum());
        }
    }
}

#[test]
fn extrusions_never_exceed_the_miter_limit() {
    for limit in [0.0, 0.5, 1.0, 1.1, 1.5, 2.0, MAX_MITER_LIMIT, 3.0, 100.0, f32::INFINITY, f32::NAN, -1.0] {
        let style = LineStyle::new(LineJoin::Miter, LineCap::Butt).with_miter_limit(limit);
        let max = f64::from(style.effective_miter_limit()).max(1.0) * 63.0;
        for deg in (1..180).step_by(3) {
            let a = f64::from(deg) * PI / 180.0;
            let p = [(1000.0 * a.cos()).round() as i32 + 1000, (1000.0 * a.sin()).round() as i32];
            let (out, _) = tessellate(&[[0, 0], [1000, 0], p], false, &style);
            for v in &out.vertices {
                let el = f64::from(v.extrude[0]).hypot(f64::from(v.extrude[1]));
                // Miter tips round inwards, so the limit holds exactly; unit normals may round up by half a step.
                let slack = if v.flags & LineVertex::FLAG_JOIN != 0 { 0.0 } else { 0.75 };
                assert!(el <= max + slack, "limit {limit}, turn {deg}°: {:?} ({el})", v.extrude);
            }
        }
    }
}

#[test]
fn miter_becomes_bevel_beyond_the_limit() {
    let has_tip = |deg: f64, limit: f32| {
        let a = deg * PI / 180.0;
        let p = [(1000.0 * a.cos()).round() as i32 + 1000, (1000.0 * a.sin()).round() as i32];
        let style = LineStyle::new(LineJoin::Miter, LineCap::Butt).with_miter_limit(limit);
        let (out, _) = tessellate(&[[0, 0], [1000, 0], p], false, &style);
        out.vertices.iter().any(|v| v.flags == LineVertex::FLAG_JOIN && v.side != 0)
    };
    // Limit 2 allows turns up to 120°.
    assert!(has_tip(90.0, 2.0));
    assert!(has_tip(119.0, 2.0));
    assert!(!has_tip(121.0, 2.0));
    assert!(!has_tip(179.0, 2.0));
    // Limit √2 allows up to 90°.
    assert!(has_tip(89.0, std::f32::consts::SQRT_2));
    assert!(!has_tip(91.0, std::f32::consts::SQRT_2));
    // Below 1 every join is a bevel.
    assert!(!has_tip(10.0, 0.9));
}

#[test]
fn dist_runs_along_the_line() {
    let pts = [[0, 0], [300, 0], [300, 400], [0, 400], [0, 800], [7, 801]];
    for style in styles() {
        for closed in [false, true] {
            let (out, _) = tessellate(&pts, closed, &style);
            let mut cumulative = vec![0.0f64];
            let n = if closed { pts.len() + 1 } else { pts.len() };
            for i in 1..n {
                let (a, b) = (pts[i - 1], pts[i % pts.len()]);
                let d = f64::from(b[0] - a[0]).hypot(f64::from(b[1] - a[1]));
                cumulative.push(cumulative[i - 1] + d);
            }
            let total = *cumulative.last().unwrap();
            // Never decreasing in emission order, from 0 to the full length.
            for w in out.vertices.windows(2) {
                assert!(w[1].dist >= w[0].dist, "{style:?}: dist decreases: {:?} then {:?}", w[0], w[1]);
            }
            assert_eq!(out.vertices[0].dist, 0.0);
            assert!((f64::from(out.vertices.last().unwrap().dist) - total).abs() < 1e-3);
            // Each vertex carries the distance of the point it is anchored to.
            for v in &out.vertices {
                let p = [i32::from(v.pos[0]), i32::from(v.pos[1])];
                let ok = (0..n).any(|i| pts[i % pts.len()] == p && (cumulative[i] - f64::from(v.dist)).abs() < 1e-3);
                assert!(ok, "{style:?} closed={closed}: {v:?}");
            }
        }
    }
}

#[test]
fn collinear_points_merge_into_one_segment() {
    let straight = [[0, 0], [400, 200]];
    let dotted = [[0, 0], [100, 50], [200, 100], [200, 100], [300, 150], [400, 200]];
    for style in styles() {
        let (a, _) = tessellate(&straight, false, &style);
        let (b, _) = tessellate(&dotted, false, &style);
        assert_eq!(a, b, "{style:?}");
    }
    // A ring may start in the middle of a straight edge: no join is needed there.
    let ring = [[50, 0], [100, 0], [100, 100], [0, 100], [0, 0]];
    let (out, _) = tessellate(&ring, true, &LineStyle::new(LineJoin::Miter, LineCap::Butt));
    assert_eq!(out.vertices.len(), 5 * 4 + 4 * 2);
    assert_clean(&ring, true, &LineStyle::new(LineJoin::Miter, LineCap::Butt));
}

#[test]
fn duplicate_points_are_skipped() {
    let clean = [[0, 0], [100, 0], [100, 100]];
    let dup = [[0, 0], [0, 0], [100, 0], [100, 0], [100, 0], [100, 100], [100, 100]];
    for style in styles() {
        for closed in [false, true] {
            assert_eq!(tessellate(&clean, closed, &style).0, tessellate(&dup, closed, &style).0);
        }
    }
}

#[test]
fn degenerate_lines_append_nothing() {
    let mut tess = LineTessellator::new();
    let mut out = LineBuffers::new();
    tess.tessellate(&[[0, 0], [10, 0]], false, &LineStyle::default(), &mut out);
    let before = out.clone();
    for style in styles() {
        for closed in [false, true] {
            let empty: [[i32; 2]; 0] = [];
            for pts in [&empty[..], &[[5, 5]][..], &[[5, 5], [5, 5], [5, 5]][..]] {
                let range = tess.tessellate(pts, closed, &style, &mut out);
                assert_eq!(range, 4..4);
                assert_eq!(out, before);
            }
        }
    }
}

#[test]
fn rings_starting_at_a_slight_turn_use_every_vertex() {
    // From the fixtures: the closing join turns by about a degree, so its last step rounds to nothing and its copy
    // of the first vertex must not be left unused.
    for (ring, join) in [
        (vec![[514, 2908], [614, 2910], [622, 2910], [620, 2979], [500, 2979]], LineJoin::Miter),
        (vec![[1740, 3164], [1736, 3337], [1651, 3336], [1654, 3163]], LineJoin::Round),
    ] {
        for start in 0..ring.len() {
            let mut rotated = ring.clone();
            rotated.rotate_left(start);
            let style = LineStyle::new(join, LineCap::Butt);
            tessellate(&rotated, true, &style);
            assert_clean(&rotated, true, &style);
        }
    }
}

#[test]
fn nearly_straight_segments_share_vertices() {
    // Turns too small to change the quantised normal need no join and no new vertices.
    let (out, _) = tessellate(&[[0, 0], [1000, 0], [2000, 1]], false, &LineStyle::default());
    assert_eq!(out.vertices.len(), 6);
    assert_eq!(out.indices.len(), 12);
    assert_clean(&[[0, 0], [1000, 0], [2000, 1]], false, &LineStyle::default());
}

#[test]
fn flags_mark_joins_caps_and_fans() {
    let pts = [[0, 0], [100, 0], [100, 100]];
    let (out, _) = tessellate(&pts, false, &LineStyle::new(LineJoin::Round, LineCap::Round));
    let count = |f: u8| out.vertices.iter().filter(|v| v.flags == f).count();
    assert_eq!(count(0), 8);
    assert_eq!(count(LineVertex::FLAG_JOIN | LineVertex::FLAG_ROUND), 4);
    assert_eq!(count(LineVertex::FLAG_CAP | LineVertex::FLAG_ROUND), 18);
    let (out, _) = tessellate(&pts, false, &LineStyle::new(LineJoin::Miter, LineCap::Square));
    let caps: Vec<_> = out.vertices.iter().filter(|v| v.flags == LineVertex::FLAG_CAP).collect();
    assert_eq!(caps.len(), 4);
    assert!(caps.iter().all(|v| v.side != 0));
    assert_eq!(out.vertices.iter().filter(|v| v.flags == LineVertex::FLAG_JOIN).count(), 2);
}

#[test]
fn caps_and_joins_have_one_side_sign_on_their_rim() {
    // A fan's rim must not mix +1 and -1, or the interpolated side would cross zero along the outline.
    for style in styles() {
        let (out, _) = tessellate(&[[0, 0], [100, 0], [150, 80]], false, &style);
        for t in out.indices.chunks_exact(3) {
            let s: Vec<i8> = t.iter().map(|&i| out.vertices[i as usize].side).collect();
            if s.contains(&0) {
                let rim: Vec<i8> = s.into_iter().filter(|&x| x != 0).collect();
                assert!(rim.windows(2).all(|w| w[0] == w[1]), "{style:?}: mixed rim sides in {t:?}");
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Rasterised ("visual") checks.

#[test]
fn straight_segment_area_matches_width_times_length() {
    let hw = 20.0;
    let w = 2.0 * hw;
    for (a, b) in [([0, 0], [200, 0]), ([0, 0], [0, 200]), ([0, 0], [120, 160]), ([10, 7], [-150, 80])] {
        let l = f64::from(b[0] - a[0]).hypot(f64::from(b[1] - a[1]));
        for cap in CAPS {
            let style = LineStyle::new(LineJoin::Miter, cap);
            let report = raster(&[a, b], false, &style, hw, 0.25);
            assert!(report.is_clean(), "{cap:?}: {report:?}");
            let expected = match cap {
                LineCap::Butt => l * w,
                LineCap::Square => (l + w) * w,
                LineCap::Round => l * w + PI * hw * hw,
            };
            // Normals are quantised to 1/63, which can narrow a line by up to 1.1% in some directions.
            let err = (report.area - expected).abs() / expected;
            assert!(err < 0.015, "{cap:?} {a:?}-{b:?}: area {} vs {expected} ({:.2}%)", report.area, err * 100.0);
        }
    }
}

#[test]
fn l_turn_has_no_gaps_for_any_join() {
    let l = [[0, 0], [200, 0], [200, 200]];
    for join in JOINS {
        let style = LineStyle::new(join, LineCap::Butt);
        assert_clean(&l, false, &style);

        // The literal check: every sample within half a width of the polyline is covered, except, for a bevel,
        // the corner it cuts off (beyond the chord between the outer corners).
        let (out, _) = tessellate(&l, false, &style);
        let pos = extruded(&out, HW);
        let grid = crate::support::raster::Grid::covering([-60.0, -60.0], [260.0, 260.0], 1.0);
        let mut cells = vec![0u8; grid.w * grid.h];
        for t in out.indices.chunks_exact(3) {
            grid.fill_triangle([pos[t[0] as usize], pos[t[1] as usize], pos[t[2] as usize]], &mut cells);
        }
        let corner = [200.0, 0.0];
        let mut missing = 0;
        for j in 0..grid.h {
            for i in 0..grid.w {
                let p = grid.sample(i, j);
                let d = seg_dist(p, [0.0, 0.0], corner).min(seg_dist(p, corner, [200.0, 200.0]));
                // Stay inside the butt ends.
                if d > HW - TOL || p[0] < 0.0 || p[1] > 200.0 {
                    continue;
                }
                // The bevel chord runs from (200, -hw) to (200 + hw, 0): points beyond it are cut off.
                if join == LineJoin::Bevel && (p[0] - 200.0) - p[1] > HW - 2.0 * TOL {
                    continue;
                }
                if cells[j * grid.w + i] == 0 {
                    missing += 1;
                }
            }
        }
        assert_eq!(missing, 0, "{join:?}: samples within half a width are not covered");
    }
}

#[test]
fn every_turn_angle_and_join() {
    for style in styles() {
        for deg in (0..=180).step_by(10).chain([1, 2, 5, 89, 91, 119, 121, 175, 178, 179]) {
            let a = f64::from(deg) * PI / 180.0;
            for sign in [1.0, -1.0] {
                let p = [(150.0 * a.cos()).round() as i32 + 150, (sign * 150.0 * a.sin()).round() as i32];
                assert_clean(&[[0, 0], [150, 0], p], false, &style);
            }
        }
    }
}

#[test]
fn custom_miter_limits() {
    for limit in [1.0, 1.2, 1.5, MAX_MITER_LIMIT] {
        let style = LineStyle::new(LineJoin::Miter, LineCap::Butt).with_miter_limit(limit);
        for deg in (5..180).step_by(10) {
            let a = f64::from(deg) * PI / 180.0;
            let p = [(150.0 * a.cos()).round() as i32 + 150, (150.0 * a.sin()).round() as i32];
            assert_clean(&[[0, 0], [150, 0], p], false, &style);
        }
    }
}

#[test]
fn hairpins() {
    for style in styles() {
        // Exactly back on itself, and back past the start.
        assert_clean(&[[0, 0], [200, 0], [0, 0]], false, &style);
        assert_clean(&[[0, 0], [200, 0], [-100, 0]], false, &style);
        assert_clean(&[[0, 0], [200, 100], [100, 50], [300, 150]], false, &style);
        // Almost back on itself.
        assert_clean(&[[0, 0], [300, 0], [0, 1]], false, &style);
        assert_clean(&[[0, 0], [300, 0], [0, -1]], false, &style);
        // A closed ring of two points is a line there and back.
        assert_clean(&[[0, 0], [200, 50]], true, &style);
    }
}

#[test]
fn short_segments_next_to_sharp_turns_do_not_spike() {
    // Segments of a few units, far shorter than the half-width of 40, between sharp turns.
    let zigzag = [[0, 0], [100, 0], [101, 3], [0, 4], [2, 5], [102, 6], [103, 6], [103, 7], [0, 8]];
    let tiny_teeth: Vec<[i32; 2]> = (0..20).map(|i| [i * 2, if i % 2 == 0 { 0 } else { 3 }]).collect();
    let spiral = [[0, 0], [10, 0], [10, 10], [1, 10], [1, 2], [8, 2], [8, 8], [3, 8], [3, 4], [6, 4]];
    for style in styles() {
        assert_clean(&zigzag, false, &style);
        assert_clean(&tiny_teeth, false, &style);
        assert_clean(&spiral, false, &style);
        assert_clean(&spiral, true, &style);
    }
}

#[test]
fn nearly_touching_strokes() {
    // The arms of a sharp V almost touch far from their joint, and two parts of a ring lie exactly one width apart:
    // neither may leave anything uncovered that the tessellation is held to (found by proptest).
    let v = [[147, 23], [17, 104], [125, 1], [135, 0], [110, 138]];
    let report = raster(&v, true, &LineStyle::new(LineJoin::Bevel, LineCap::Butt), 3.371_013_939_109_112, 0.5);
    assert!(report.is_clean(), "{report:?}");
    let ring = [[1497, 2714], [1497, 2733], [1435, 2732], [1435, 2702], [1448, 2702], [1447, 2714], [1479, 2714]];
    for style in styles() {
        let report = raster(&ring, true, &style, 6.0, 0.5);
        assert!(report.is_clean(), "{style:?}: {report:?}");
    }
}

#[test]
fn closed_outlines() {
    let square = [[0, 0], [200, 0], [200, 200], [0, 200]];
    let star: Vec<[i32; 2]> = (0..10)
        .map(|i| {
            let a = f64::from(i) * PI / 5.0;
            let r = if i % 2 == 0 { 200.0 } else { 70.0 };
            [(r * a.cos()).round() as i32, (r * a.sin()).round() as i32]
        })
        .collect();
    for style in styles() {
        assert_clean(&square, true, &style);
        assert_clean(&star, true, &style);
        let mut reversed = star.clone();
        reversed.reverse();
        assert_clean(&reversed, true, &style);
    }
}

#[test]
fn polyline_stays_within_the_reach() {
    // Covered samples never lie further than miter limit × half-width from the line (checked by `far` in every
    // report); here explicitly with a long random-looking polyline.
    let pts: Vec<[i32; 2]> = (0..40)
        .map(|i| {
            let x = (i * 37) % 23 * 25;
            let y = (i * 53) % 29 * 20;
            [x, y]
        })
        .collect();
    for style in styles() {
        let report = assert_clean(&pts, false, &style);
        assert_eq!(report.far, 0);
        assert!(report.covered > 0);
    }
}

#[test]
fn round_style_covers_exactly_the_distance_band() {
    // With round joins and caps the stroke is every point within half a width of the polyline.
    let pts = [[0, 0], [150, 20], [60, 90], [200, 160], [210, 160], [0, 200]];
    let (out, _) = tessellate(&pts, false, &LineStyle::new(LineJoin::Round, LineCap::Round));
    let reference = Reference::new(&pts, false, &LineStyle::new(LineJoin::Round, LineCap::Round), HW);
    let pos = extruded(&out, HW);
    let grid = crate::support::raster::Grid::covering([-50.0, -50.0], [260.0, 260.0], 1.0);
    let mut cells = vec![0u8; grid.w * grid.h];
    for t in out.indices.chunks_exact(3) {
        grid.fill_triangle([pos[t[0] as usize], pos[t[1] as usize], pos[t[2] as usize]], &mut cells);
    }
    let fp: Vec<[f64; 2]> = pts.iter().map(|p| [f64::from(p[0]), f64::from(p[1])]).collect();
    for j in 0..grid.h {
        for i in 0..grid.w {
            let p = grid.sample(i, j);
            let d = fp.windows(2).map(|w| seg_dist(p, w[0], w[1])).fold(f64::INFINITY, f64::min);
            let covered = cells[j * grid.w + i] > 0;
            if d < HW - TOL {
                assert!(covered, "{p:?} at distance {d} is not covered");
            }
            if d > HW + TOL {
                assert!(!covered, "{p:?} at distance {d} is covered");
            }
            // The reference draws its arcs as fine polygons, which stay within 0.05 units of the circle.
            if !(HW - 0.05..=HW).contains(&d) {
                assert_eq!(reference.contains(p), d <= HW, "reference disagrees at {p:?}");
            }
        }
    }
}

#[test]
fn huge_coordinates_are_clipped() {
    let style = LineStyle::new(LineJoin::Round, LineCap::Round);
    let pts = [[-100_000, 50], [100_000, 50], [100_000, 60], [5, 60]];
    let (out, _) = tessellate(&pts, false, &style);
    assert!(!out.vertices.is_empty());
    // The first piece starts on the border, at the distance it has along the original line.
    let first = out.vertices[0];
    assert_eq!(first.pos, [i16::MIN, 50]);
    assert!((f64::from(first.dist) - (100_000.0 - 32_768.0)).abs() < 0.01);
    // The second piece continues with the original distances.
    let last = out.vertices.last().unwrap();
    assert_eq!(last.pos, [5, 60]);
    assert!((f64::from(last.dist) - (200_000.0 + 10.0 + 99_995.0)).abs() < 0.1);
    // A slanted line keeps its direction: its border point lies exactly on it.
    let (out, _) = tessellate(&[[-100_000, -50_000], [1_000, 500]], false, &style);
    assert_eq!(out.vertices[0].pos, [i16::MIN, -16_384]);
    assert!((f64::from(out.vertices[0].dist) - 33_616.0 * 5f64.sqrt()).abs() < 0.01);

    for style in styles() {
        for pts in [
            vec![[i32::MIN, i32::MIN], [i32::MAX, i32::MAX]],
            vec![[i32::MAX, 0], [i32::MIN, 0], [0, i32::MAX], [0, i32::MIN]],
            vec![[40_000, 40_000], [50_000, 50_000]],
            vec![[0, 0], [40_000, 0], [40_000, 100], [0, 100]],
        ] {
            for closed in [false, true] {
                tessellate(&pts, closed, &style);
            }
        }
    }
}

#[test]
fn shared_buffer_indices_are_absolute() {
    let mut tess = LineTessellator::new();
    let mut out = LineBuffers::new();
    let style = LineStyle::new(LineJoin::Round, LineCap::Round);
    let a = tess.tessellate(&[[0, 0], [100, 0]], false, &style, &mut out);
    let split = out.indices.len();
    let b = tess.tessellate(&[[0, 50], [100, 50], [100, 150]], false, &style, &mut out);
    assert_eq!(a.end, b.start);
    assert!(out.indices[..split].iter().all(|i| a.contains(i)));
    check_line_structure(&out, &b, split, 1.02);
    assert_eq!(out.vertex_bytes().len(), out.vertices.len() * 12);
    assert_eq!(out.index_bytes().len(), out.indices.len() * 4);
    out.clear();
    assert!(out.is_empty());
}
