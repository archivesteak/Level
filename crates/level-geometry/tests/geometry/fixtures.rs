//! Real tiles: every polygon and line of the z14 OpenMapTiles fixtures (downtown Portland).

use level_geometry::{FillBuffers, FillTessellator, LineBuffers, LineCap, LineJoin, LineStyle, LineTessellator};

use crate::fill::{coverage_mismatches, triangle_area2};
use crate::line::reach;
use crate::support::mvt::{TileGeometry, densest_tile, fixture_tiles};
use crate::support::stroke::check_line;
use crate::support::{check_fill_structure, check_line_structure};

/// The polygons of an MVT polygon feature, grouped the way the MVT specification defines (an exterior ring with
/// positive area followed by its holes with negative area; zero-area rings and leading holes dropped).
fn polygons(rings: &[Vec<[i32; 2]>]) -> Vec<Vec<&[[i32; 2]]>> {
    let mut out: Vec<Vec<&[[i32; 2]]>> = Vec::new();
    for r in rings {
        let a = level_geometry::ring_area2(r);
        if a > 0 {
            out.push(vec![r]);
        } else if a < 0
            && let Some(p) = out.last_mut()
        {
            p.push(r);
        }
    }
    out
}

/// Twice the net area of a polygon (exterior minus holes).
fn net_area2(polygon: &[&[[i32; 2]]]) -> i128 {
    polygon.iter().map(|r| level_geometry::ring_area2(r)).sum()
}

#[test]
fn fills_on_every_fixture_tile() {
    let mut tess = FillTessellator::new();
    let mut out = FillBuffers::new();
    let mut single = FillBuffers::new();
    let (mut count, mut vertices, mut triangles) = (0usize, 0usize, 0usize);
    let mut area_mismatches = Vec::new();
    for path in fixture_tiles() {
        let tile = TileGeometry::load(&path);
        out.clear();
        for rings in &tile.polygons {
            let from = out.indices.len();
            let range = tess.tessellate_multipolygon(rings.iter().map(Vec::as_slice), &mut out).expect("tessellates");
            check_fill_structure(&out, &range, from);
            // Polygon by polygon, the same result as tessellating each on its own.
            single.clear();
            single.vertices.extend_from_slice(&out.vertices[..range.start as usize]);
            for polygon in polygons(rings) {
                let from = single.indices.len();
                tess.tessellate(&polygon, &mut single).expect("tessellates");
                let got = i128::from(triangle_area2(&single, &single.indices[from..]));
                if got != net_area2(&polygon) {
                    area_mismatches.push((path.display().to_string(), net_area2(&polygon), got));
                }
                count += 1;
            }
            assert_eq!(single.vertices, out.vertices);
            assert_eq!(single.indices, out.indices[from..]);
        }
        vertices += out.vertices.len();
        triangles += out.indices.len() / 3;
    }
    eprintln!("fills: {count} polygons, {vertices} vertices, {triangles} triangles");
    assert!(count > 10_000, "fixtures decoded ({count} polygons)");
    assert!(area_mismatches.is_empty(), "triangulated area differs from polygon area: {area_mismatches:?}");
}

#[test]
fn fills_on_the_densest_tile_cover_exactly_their_polygons() {
    let (path, tile) = densest_tile();
    let mut tess = FillTessellator::new();
    let mut out = FillBuffers::new();
    let mut bad = Vec::new();
    let mut count = 0;
    for (k, rings) in tile.polygons.iter().enumerate() {
        // Polygon by polygon: polygons of one feature may overlap, which even-odd coverage would count as outside.
        for polygon in polygons(rings) {
            let from = out.indices.len();
            tess.tessellate(&polygon, &mut out).expect("tessellates");
            let mismatches = coverage_mismatches(&polygon, &out, &out.indices[from..], 20_000);
            if mismatches > 0 {
                bad.push((k, mismatches));
            }
            count += 1;
        }
    }
    eprintln!("{}: {count} polygons rasterised", path.display());
    assert!(bad.is_empty(), "features whose triangles do not cover exactly their polygon: {bad:?}");
}

/// The three style families the benchmarks measure.
const STYLES: [LineStyle; 3] = [
    LineStyle::new(LineJoin::Miter, LineCap::Butt),
    LineStyle::new(LineJoin::Bevel, LineCap::Square),
    LineStyle::new(LineJoin::Round, LineCap::Round),
];

#[test]
fn lines_on_every_fixture_tile() {
    let mut tess = LineTessellator::new();
    let mut out = LineBuffers::new();
    let mut lines = 0usize;
    for path in fixture_tiles() {
        let tile = TileGeometry::load(&path);
        for style in &STYLES {
            out.clear();
            let open = tile.lines.iter().map(|l| (l.as_slice(), false));
            let outlines = tile.polygons.iter().flatten().map(|r| (r.as_slice(), true));
            for (points, closed) in open.chain(outlines) {
                let from = out.indices.len();
                let range = tess.tessellate(points, closed, style, &mut out);
                check_line_structure(&out, &range, from, reach(style));
                let appended = &out.vertices[range.start as usize..];
                assert!(appended.windows(2).all(|w| w[1].dist >= w[0].dist), "dist never decreases");
                lines += 1;
            }
        }
    }
    eprintln!("lines: {lines} lines and outlines tessellated");
}

#[test]
fn lines_on_the_densest_tile_match_their_reference_stroke() {
    let (path, tile) = densest_tile();
    let hw = 16.0;
    let mut tess = LineTessellator::new();
    let mut out = LineBuffers::new();
    for style in &STYLES {
        let mut bad = Vec::new();
        let mut area = 0.0;
        for (k, points) in tile.lines.iter().enumerate() {
            out.clear();
            tess.tessellate(points, false, style, &mut out);
            let report = check_line(points, false, style, &out, &out.indices, hw, 2.0, 0.04 * hw);
            if !report.is_clean() {
                bad.push((k, report));
            }
            area += report.area;
        }
        eprintln!("{}: {} lines, {style:?}, {:.0} units² covered", path.display(), tile.lines.len(), area);
        assert!(bad.is_empty(), "{style:?}: lines that differ from their reference: {bad:?}");
    }
}

#[test]
fn outlines_on_the_densest_tile_match_their_reference_stroke() {
    let (_, tile) = densest_tile();
    let hw = 6.0;
    let mut tess = LineTessellator::new();
    let mut out = LineBuffers::new();
    for style in &STYLES {
        let mut bad = Vec::new();
        for (k, ring) in tile.polygons.iter().flatten().enumerate() {
            out.clear();
            tess.tessellate(ring, true, style, &mut out);
            let report = check_line(ring, true, style, &out, &out.indices, hw, 1.0, 0.04 * hw);
            if !report.is_clean() {
                bad.push((k, report));
            }
        }
        assert!(bad.is_empty(), "{style:?}: outlines that differ from their reference: {bad:?}");
    }
}
