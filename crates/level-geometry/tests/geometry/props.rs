//! Robustness: random polylines and polygons never panic and always produce valid buffers; random valid input
//! produces exactly the right coverage.

use std::f64::consts::TAU;

use level_geometry::{
    FillBuffers, FillTessellator, LineBuffers, LineCap, LineJoin, LineStyle, LineTessellator, ring_area2,
};
use proptest::prelude::*;

use crate::fill::{coverage_mismatches, triangle_area2};
use crate::line::reach;
use crate::support::stroke::check_line;
use crate::support::{check_fill_structure, check_line_structure};

/// Coordinates biased towards trouble: a tiny range (duplicates, collinear points, hairpins), the tile range, the
/// `i16` border, and anything at all.
fn coord() -> impl Strategy<Value = i32> {
    prop_oneof![
        4 => -6..6i32,
        4 => -64..4160i32,
        1 => -40_000..40_000i32,
        1 => any::<i32>(),
    ]
}

fn point() -> impl Strategy<Value = [i32; 2]> {
    [coord(), coord()]
}

/// A list of points drawn from a small pool, so that duplicates, repeats and back-tracking are common.
fn points(max: usize) -> impl Strategy<Value = Vec<[i32; 2]>> {
    prop_oneof![
        prop::collection::vec(point(), 0..max),
        (prop::collection::vec(point(), 1..5), prop::collection::vec(any::<prop::sample::Index>(), 0..max))
            .prop_map(|(pool, picks)| picks.iter().map(|i| *i.get(&pool)).collect()),
    ]
}

fn style() -> impl Strategy<Value = LineStyle> {
    let join = prop_oneof![Just(LineJoin::Miter), Just(LineJoin::Bevel), Just(LineJoin::Round)];
    let cap = prop_oneof![Just(LineCap::Butt), Just(LineCap::Square), Just(LineCap::Round)];
    let limit = prop_oneof![
        4 => Just(LineStyle::DEFAULT_MITER_LIMIT),
        4 => -1.0f32..3.0,
        1 => Just(f32::NAN),
        1 => Just(f32::INFINITY),
        1 => Just(f32::NEG_INFINITY),
    ];
    (join, cap, limit).prop_map(|(j, c, m)| LineStyle::new(j, c).with_miter_limit(m))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, ..ProptestConfig::default() })]

    #[test]
    fn lines_never_panic_and_stay_valid(pts in points(24), closed in any::<bool>(), style in style()) {
        let mut out = LineBuffers::new();
        let mut tess = LineTessellator::new();
        // Something already in the buffer, so absolute indices are exercised.
        tess.tessellate(&[[0, 0], [5, 5]], false, &style, &mut out);
        let from = out.indices.len();
        let range = tess.tessellate(&pts, closed, &style, &mut out);
        check_line_structure(&out, &range, from, reach(&style));
        let appended = &out.vertices[range.start as usize..];
        prop_assert!(appended.windows(2).all(|w| w[1].dist >= w[0].dist));
    }

    #[test]
    fn fills_never_panic_and_stay_valid(rings in prop::collection::vec(points(16), 0..5)) {
        let refs: Vec<&[[i32; 2]]> = rings.iter().map(Vec::as_slice).collect();
        let mut tess = FillTessellator::new();
        let mut out = FillBuffers::new();
        tess.tessellate(&[&[[0, 0], [9, 0], [0, 9]]], &mut out).unwrap();
        let from = out.indices.len();
        let range = tess.tessellate(&refs, &mut out).unwrap();
        check_fill_structure(&out, &range, from);
        let from = out.indices.len();
        let range = tess.tessellate_multipolygon(refs.iter().copied(), &mut out).unwrap();
        check_fill_structure(&out, &range, from);
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 300, ..ProptestConfig::default() })]

    /// Small random polylines, rasterised at random widths, match their reference stroke: no gaps, no spikes.
    #[test]
    fn lines_match_their_reference_stroke(
        pts in prop::collection::vec([0..160i32, 0..160i32], 2..9),
        closed in any::<bool>(),
        style in style(),
        hw in 2.0f64..40.0,
    ) {
        let mut out = LineBuffers::new();
        LineTessellator::new().tessellate(&pts, closed, &style, &mut out);
        let report = check_line(&pts, closed, &style, &out, &out.indices, hw, (hw / 8.0).max(0.5), 0.04 * hw);
        prop_assert!(report.is_clean(), "{:?}", report);
    }

    /// Random simple polygons with holes (star-shaped exteriors, small convex holes well inside them) are
    /// triangulated exactly: every sample is covered once if inside and never if outside, and the areas agree.
    #[test]
    fn valid_polygons_are_triangulated_exactly(
        centre in [0..4000i32, 0..4000i32],
        spokes in prop::collection::vec((0.0f64..TAU, 50.0f64..1500.0), 3..40),
        holes in prop::collection::vec((0.0f64..TAU, 0.0f64..1.0, 5.0f64..60.0, 3usize..7), 0..6),
    ) {
        let Some(exterior) = star(centre, spokes) else { return Ok(()) };
        let c = [f64::from(centre[0]), f64::from(centre[1])];
        // The exterior contains the disk around its centre out to its nearest edge.
        let inradius = (0..exterior.len())
            .map(|i| seg_dist_i(c, exterior[i], exterior[(i + 1) % exterior.len()]))
            .fold(f64::INFINITY, f64::min);
        let mut hole_rings: Vec<Vec<[i32; 2]>> = Vec::new();
        let mut placed: Vec<([f64; 2], f64)> = Vec::new();
        for (angle, frac, r, sides) in holes {
            let room = inradius - r - 3.0;
            if room <= 0.0 {
                continue;
            }
            let hc = [c[0] + frac * room * angle.cos(), c[1] + frac * room * angle.sin()];
            if placed.iter().any(|(pc, pr)| (pc[0] - hc[0]).hypot(pc[1] - hc[1]) < pr + r + 3.0) {
                continue;
            }
            placed.push((hc, r));
            hole_rings.push(
                (0..sides)
                    .map(|k| {
                        let a = TAU * k as f64 / sides as f64 + angle;
                        [(hc[0] + r * a.cos()).round() as i32, (hc[1] + r * a.sin()).round() as i32]
                    })
                    .collect(),
            );
        }
        let mut rings: Vec<&[[i32; 2]]> = vec![&exterior];
        rings.extend(hole_rings.iter().map(Vec::as_slice));
        let mut out = FillBuffers::new();
        let range = FillTessellator::new().tessellate(&rings, &mut out).unwrap();
        check_fill_structure(&out, &range, 0);
        prop_assert_eq!(coverage_mismatches(&rings, &out, &out.indices, 1 << 16), 0);
        let expected = ring_area2(&exterior).abs() - hole_rings.iter().map(|h| ring_area2(h).abs()).sum::<i128>();
        prop_assert_eq!(i128::from(triangle_area2(&out, &out.indices)), expected);
    }
}

/// The convex hull of `points` (Andrew's monotone chain, exact), counterclockwise in y-up terms, without collinear
/// points.
fn convex_hull(mut points: Vec<[i32; 2]>) -> Vec<[i32; 2]> {
    points.sort_unstable();
    points.dedup();
    if points.len() < 3 {
        return points;
    }
    let turn = |o: [i32; 2], a: [i32; 2], b: [i32; 2]| {
        i64::from(a[0] - o[0]) * i64::from(b[1] - o[1]) - i64::from(a[1] - o[1]) * i64::from(b[0] - o[0])
    };
    let mut hull: Vec<[i32; 2]> = Vec::new();
    for pass in 0..2 {
        let start = hull.len();
        let ordered: Vec<[i32; 2]> = if pass == 0 { points.clone() } else { points.iter().rev().copied().collect() };
        for p in ordered {
            while hull.len() >= start + 2 && turn(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0 {
                hull.pop();
            }
            hull.push(p);
        }
        hull.pop();
    }
    hull
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 500, ..ProptestConfig::default() })]

    /// Convex polygons (the fan fast path), in either winding and with extra points on their edges, are triangulated
    /// exactly.
    #[test]
    fn convex_polygons_are_triangulated_exactly(
        points in prop::collection::vec([-2000..2000i32, -2000..2000i32], 3..30),
        reverse in any::<bool>(),
        split in any::<prop::sample::Index>(),
    ) {
        let mut hull = convex_hull(points);
        prop_assume!(hull.len() >= 3);
        // A point in the middle of an edge, where the edge's midpoint is a whole unit.
        let i = split.index(hull.len());
        let (a, b) = (hull[i], hull[(i + 1) % hull.len()]);
        if (a[0] + b[0]) % 2 == 0 && (a[1] + b[1]) % 2 == 0 {
            hull.insert(i + 1, [(a[0] + b[0]) / 2, (a[1] + b[1]) / 2]);
        }
        if reverse {
            hull.reverse();
        }
        let rings: [&[[i32; 2]]; 1] = [&hull];
        let mut out = FillBuffers::new();
        let range = FillTessellator::new().tessellate(&rings, &mut out).unwrap();
        check_fill_structure(&out, &range, 0);
        prop_assert_eq!(out.vertices.len(), hull.len());
        prop_assert_eq!(coverage_mismatches(&rings, &out, &out.indices, 1 << 16), 0);
        prop_assert_eq!(i128::from(triangle_area2(&out, &out.indices)), ring_area2(&hull).abs());
    }
}

/// A star-shaped polygon around `centre` with one vertex per spoke (angle, radius), or `None` if the spokes leave a
/// gap of half a turn or more (the polygon would not be star-shaped) or fewer than three remain.
fn star(centre: [i32; 2], mut spokes: Vec<(f64, f64)>) -> Option<Vec<[i32; 2]>> {
    spokes.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Keep spokes at least 0.05 rad apart, so rounding to whole units cannot reorder them.
    let mut kept: Vec<(f64, f64)> = Vec::new();
    for s in spokes {
        if kept.last().is_none_or(|k| s.0 - k.0 >= 0.05) {
            kept.push(s);
        }
    }
    if kept.len() >= 2 && kept[0].0 + TAU - kept[kept.len() - 1].0 < 0.05 {
        kept.pop();
    }
    if kept.len() < 3 {
        return None;
    }
    let gaps = kept.windows(2).map(|w| w[1].0 - w[0].0).chain([kept[0].0 + TAU - kept[kept.len() - 1].0]);
    if gaps.fold(0.0f64, f64::max) >= std::f64::consts::PI - 0.01 {
        return None;
    }
    let c = [f64::from(centre[0]), f64::from(centre[1])];
    Some(
        kept.iter().map(|&(a, r)| [(c[0] + r * a.cos()).round() as i32, (c[1] + r * a.sin()).round() as i32]).collect(),
    )
}

fn seg_dist_i(p: [f64; 2], a: [i32; 2], b: [i32; 2]) -> f64 {
    crate::support::stroke::seg_dist(p, [f64::from(a[0]), f64::from(a[1])], [f64::from(b[0]), f64::from(b[1])])
}
