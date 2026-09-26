//! Building buckets from the real OpenMapTiles fixtures (downtown Portland) with Level Style layers: fills, outlines,
//! lines, circles, filters, and paint computed per feature. Synthetic tiles pin down where circles are built.

use std::collections::HashSet;
use std::io::Read;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use level_core::bucket::{
    BuildSpec, Builder, CircleFeaturePaint, EXTENT, FillFeaturePaint, LayerBuild, LayerBuildKind, LineFeaturePaint,
    MeshKind, Part, TileBuckets,
};
use level_geometry::vertex::{CirclePaintVertex, CircleVertex};
use level_geometry::{LineCap, LineJoin, LineStyle};
use level_style::{Color, Expression, Palette, Property, PropertyType, Type};

fn fixture(z: u8, x: u32, y: u32) -> Vec<u8> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("../../fixtures/openmaptiles/{z}/{x}/{y}.pbf.gz"));
    let gz = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut out).unwrap();
    out
}

fn z14_fixtures() -> Vec<((u32, u32), Vec<u8>)> {
    let mut tiles = Vec::new();
    for x in 2607..=2610 {
        for y in 5858..=5861 {
            tiles.push(((x, y), fixture(14, x, y)));
        }
    }
    tiles
}

fn expr(source: &str, ty: Type) -> Expression {
    Expression::compile(source, ty).unwrap_or_else(|e| panic!("{source}: {e}"))
}

fn property<T: PropertyType>(source: &str, ty: Type, fallback: T) -> Property<T> {
    Property::from_expression(expr(source, ty), fallback)
}

fn layer(index: u32, source_layer: &str, kind: LayerBuildKind) -> LayerBuild {
    LayerBuild { layer: index, source_layer: source_layer.into(), filter: None, min_zoom: 0.0, max_zoom: 24.0, kind }
}

fn fill(index: u32, source_layer: &str) -> LayerBuild {
    layer(index, source_layer, LayerBuildKind::Fill { paint: FillFeaturePaint::default(), outline: None })
}

fn line(index: u32, source_layer: &str) -> LayerBuild {
    let style = LineStyle::new(LineJoin::Round, LineCap::Round);
    layer(index, source_layer, LayerBuildKind::Line { style, paint: LineFeaturePaint::default() })
}

fn circle(index: u32, source_layer: &str) -> LayerBuild {
    layer(index, source_layer, LayerBuildKind::Circle { paint: CircleFeaturePaint::default(), sort_key: None })
}

fn spec(layers: Vec<LayerBuild>) -> BuildSpec {
    BuildSpec { layers, palette: Arc::new(Palette::new()), ..BuildSpec::default() }
}

fn base_style() -> BuildSpec {
    let mut roads = line(5, "transportation");
    roads.filter = Some(expr("brunnel != 'tunnel'", Type::Bool));
    let mut outlined = fill(2, "park");
    outlined.kind =
        LayerBuildKind::Fill { paint: FillFeaturePaint::default(), outline: Some(LineFeaturePaint::default()) };
    spec(vec![
        fill(0, "landcover"),
        fill(1, "landuse"),
        outlined,
        fill(3, "water"),
        fill(4, "building"),
        roads,
        circle(6, "poi"),
    ])
}

const KINDS: [MeshKind; 6] =
    [MeshKind::Fill, MeshKind::FillPaint, MeshKind::Line, MeshKind::LinePaint, MeshKind::Circle, MeshKind::CirclePaint];

fn index_count(b: &TileBuckets, kind: MeshKind) -> usize {
    match kind {
        MeshKind::Fill => b.fill.indices.len(),
        MeshKind::FillPaint => b.fill_paint.indices.len(),
        MeshKind::Line => b.line.indices.len(),
        MeshKind::LinePaint => b.line_paint.indices.len(),
        MeshKind::Circle => b.circle.indices.len(),
        MeshKind::CirclePaint => b.circle_paint.indices.len(),
    }
}

/// Every index in range, whole triangles, and ranges sorted, non-empty, and equal (shared) or disjoint within each
/// mesh.
fn assert_valid(b: &TileBuckets, what: &str) {
    let check = |indices: &[u32], vertices: usize, name: &str| {
        assert!(indices.len().is_multiple_of(3), "{what}: {name} has a partial triangle");
        assert!(indices.iter().all(|&i| (i as usize) < vertices), "{what}: {name} index out of range");
    };
    check(&b.fill.indices, b.fill.vertices.len(), "fill");
    check(&b.fill_paint.indices, b.fill_paint.vertices.len(), "fill_paint");
    check(&b.line.indices, b.line.vertices.len(), "line");
    check(&b.line_paint.indices, b.line_paint.vertices.len(), "line_paint");
    check(&b.circle.indices, b.circle.vertices.len(), "circle");
    check(&b.circle_paint.indices, b.circle_paint.vertices.len(), "circle_paint");
    // Circles are whole quads: four corners around one centre, in quad order, two triangles each.
    let quads = |corners: Vec<CircleVertex>, indices: &[u32], name: &str| {
        assert!(corners.len().is_multiple_of(4) && indices.len() == corners.len() / 4 * 6, "{what}: {name} quads");
        for (q, quad) in corners.chunks_exact(4).enumerate() {
            assert_eq!(quad, CircleVertex::quad(quad[0].pos), "{what}: {name} quad {q}");
            let base = 4 * q as u32;
            assert_eq!(indices[6 * q..6 * q + 6], CircleVertex::QUAD_INDICES.map(|i| base + i), "{what}: {name}");
        }
    };
    quads(b.circle.vertices.clone(), &b.circle.indices, "circle");
    quads(b.circle_paint.vertices.iter().map(|v| v.circle).collect(), &b.circle_paint.indices, "circle_paint");
    assert!(b.layers.windows(2).all(|w| (w[0].layer, w[0].part) < (w[1].layer, w[1].part)), "{what}: unsorted");
    for kind in KINDS {
        let mut ranges: Vec<Range<u32>> =
            b.layers.iter().filter(|r| r.kind == kind).map(|r| r.indices.clone()).collect();
        ranges.sort_by_key(|r| (r.start, r.end));
        ranges.dedup();
        for (i, r) in ranges.iter().enumerate() {
            assert!(!r.is_empty() && r.len().is_multiple_of(3), "{what}: {kind:?} range {r:?}");
            assert!(r.end as usize <= index_count(b, kind), "{what}: {kind:?} range past the end");
            if let Some(next) = ranges.get(i + 1) {
                assert!(r.end <= next.start, "{what}: {kind:?} ranges overlap");
            }
        }
    }
}

#[test]
fn builds_every_fixture_with_valid_buffers() {
    let mut builder = Builder::new();
    let spec = base_style();
    let (mut water_tiles, mut building_triangles, mut road_triangles, mut outline_tiles) = (0, 0, 0, 0);
    let mut circles = 0;
    for ((x, y), bytes) in z14_fixtures() {
        let b = builder.build(&spec, &bytes, 14.0).unwrap_or_else(|e| panic!("14/{x}/{y}: {e}"));
        assert_valid(&b, &format!("14/{x}/{y}"));
        // Everything is in (or just around) the tile, within the MVT buffer; circles strictly inside.
        assert!(b.fill.vertices.iter().all(|&[x, y]| (-4096..8192).contains(&x) && (-4096..8192).contains(&y)));
        assert!(b.line.vertices.iter().all(|v| (-4096..8192).contains(&v.pos[0]) && (-4096..8192).contains(&v.pos[1])));
        assert!(b.circle.vertices.iter().all(|v| v.pos.iter().all(|c| (0..EXTENT as i16).contains(c))));
        circles += b.circle.vertices.len() / 4;
        let triangles = |layer, part| {
            b.layers.iter().filter(|r| r.layer == layer && r.part == part).map(|r| r.indices.len() / 3).sum::<usize>()
        };
        water_tiles += usize::from(triangles(3, Part::Fill) > 0);
        building_triangles += triangles(4, Part::Fill);
        road_triangles += triangles(5, Part::Line);
        outline_tiles += usize::from(triangles(2, Part::Outline) > 0);
        assert!(
            b.fill_paint.vertices.is_empty() && b.line_paint.vertices.is_empty() && b.circle_paint.vertices.is_empty(),
            "no per-feature paint asked"
        );
        assert_eq!(b.skipped_features, 0, "14/{x}/{y}: real tiles decode cleanly");
    }
    assert!(water_tiles >= 4, "the Willamette crosses these tiles (found water in {water_tiles})");
    assert!(building_triangles > 10_000, "downtown has lots of buildings ({building_triangles} triangles)");
    assert!(road_triangles > 10_000, "and streets ({road_triangles} triangles)");
    assert!(outline_tiles >= 4, "parks get outlines ({outline_tiles} tiles)");
    assert!(circles > 500, "and points of interest ({circles} circles)");
}

#[test]
fn level_light_builds_every_fixture() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../styles/level-light.jsonc");
    let style = level_style::Style::from_jsonc(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut builder = Builder::new();
    for theme in [None, Some("dark")] {
        let spec = BuildSpec::for_source(&style, "openmaptiles", Arc::new(style.palette(theme)));
        assert!(spec.layers.len() > 20, "Level Light's fill and line layers: {}", spec.layers.len());
        assert!(!spec.bakes_palette(), "theme switches don't rebuild Level Light's tiles");
        let (mut fills, mut lines, mut tokens) = (0, 0, 0);
        for ((x, y), bytes) in z14_fixtures() {
            let b = builder.build(&spec, &bytes, 14.0).unwrap_or_else(|e| panic!("14/{x}/{y}: {e}"));
            assert_valid(&b, &format!("Level Light 14/{x}/{y}"));
            assert_eq!(b.skipped_features, 0, "14/{x}/{y}");
            fills += b.fill.indices.len() + b.fill_paint.indices.len();
            lines += b.line.indices.len() + b.line_paint.indices.len();
            tokens += b.line_paint.vertices.iter().filter(|v| v.token != [0, 0]).count();
        }
        assert!(fills > 100_000 && lines > 100_000, "fills {fills}, lines {lines}");
        assert!(tokens > 0, "bridges pick palette tokens per feature");
    }
    // Only the style's layers of this source build anything.
    let none = BuildSpec::for_source(&style, "no-such-source", Arc::new(style.palette(None)));
    assert!(none.is_empty());
}

#[test]
fn filters_select_features() {
    let bytes = fixture(14, 2608, 5859);
    let mut builder = Builder::new();
    let all = builder.build(&spec(vec![fill(0, "landuse")]), &bytes, 14.0).unwrap();
    assert!(!all.is_empty());

    let mut none = fill(0, "landuse");
    none.filter = Some(expr("false", Type::Bool));
    let built = builder.build(&spec(vec![none]), &bytes, 14.0).unwrap();
    assert!(built.is_empty() && built.fill.indices.is_empty());

    let mut some = fill(0, "landuse");
    some.filter = Some(expr("class == 'residential'", Type::Bool));
    let built = builder.build(&spec(vec![some]), &bytes, 14.0).unwrap();
    assert!(!built.is_empty() && built.fill.indices.len() < all.fill.indices.len());

    // Filters see the tile's evaluation zoom.
    let mut from_15 = fill(0, "landuse");
    from_15.filter = Some(expr("zoom >= 15", Type::Bool));
    assert!(builder.build(&spec(vec![from_15.clone()]), &bytes, 14.0).unwrap().is_empty());
    assert_eq!(builder.build(&spec(vec![from_15]), &bytes, 15.0).unwrap().fill.indices, all.fill.indices);
}

#[test]
fn layers_outside_their_zoom_range_are_skipped() {
    let bytes = fixture(14, 2608, 5859);
    let mut builder = Builder::new();
    let mut late = fill(0, "water");
    late.min_zoom = 15.5;
    assert!(builder.build(&spec(vec![late.clone()]), &bytes, 14.0).unwrap().is_empty());
    assert!(!builder.build(&spec(vec![late]), &bytes, 15.0).unwrap().is_empty(), "shown within [15, 16)");
    let mut early = fill(0, "water");
    early.max_zoom = 14.0;
    assert!(builder.build(&spec(vec![early]), &bytes, 14.0).unwrap().is_empty());
}

#[test]
fn layers_sharing_a_source_layer_each_get_their_range() {
    let bytes = fixture(14, 2608, 5859);
    let mut builder = Builder::new();
    let built = builder.build(&spec(vec![fill(7, "water"), fill(2, "water")]), &bytes, 14.0).unwrap();
    let [first, second] = &built.layers[..] else { panic!("two ranges: {:?}", built.layers) };
    assert_eq!((first.layer, second.layer), (2, 7));
    assert_eq!(first.indices.len(), second.indices.len());
    assert!(!first.indices.is_empty());
}

#[test]
fn line_layers_draw_lines_and_polygon_outlines() {
    let bytes = fixture(14, 2608, 5859);
    let mut builder = Builder::new();
    let roads = builder.build(&spec(vec![line(0, "transportation")]), &bytes, 14.0).unwrap();
    assert_valid(&roads, "roads");
    assert_eq!(roads.layers.len(), 1);
    assert_eq!((roads.layers[0].part, roads.layers[0].kind), (Part::Line, MeshKind::Line));
    assert!(roads.fill.indices.is_empty());
    // Round joins and caps: fans with rim vertices.
    assert!(roads.line.vertices.iter().any(|v| v.flags & level_geometry::LineVertex::FLAG_ROUND != 0));

    // A line layer over polygons strokes their rings (closed: no caps).
    let rings = builder.build(&spec(vec![line(0, "building")]), &bytes, 14.0).unwrap();
    assert_valid(&rings, "building outlines");
    assert!(!rings.is_empty());
    assert!(rings.line.vertices.iter().all(|v| v.flags & level_geometry::LineVertex::FLAG_CAP == 0));
}

#[test]
fn layers_drawing_the_same_triangles_share_them() {
    let bytes = fixture(14, 2608, 5859);
    let mut builder = Builder::new();
    let roads = |index, filter: &str, join| {
        let mut layer = line(index, "transportation");
        layer.filter = Some(expr(filter, Type::Bool));
        layer.kind =
            LayerBuildKind::Line { style: LineStyle::new(join, LineCap::Round), paint: LineFeaturePaint::default() };
        layer
    };
    let minor = "class == 'minor'";
    let mut late_fill = roads(3, minor, LineJoin::Round);
    late_fill.min_zoom = 16.0;
    let mut outlined = fill(5, "building");
    outlined.kind =
        LayerBuildKind::Fill { paint: FillFeaturePaint::default(), outline: Some(LineFeaturePaint::default()) };
    let mut colored = fill(6, "building");
    colored.kind = LayerBuildKind::Fill {
        paint: FillFeaturePaint {
            color: Some(property("render_height > 10 ? #ff0000 : #00ff00", Type::Color, Color::BLACK)),
            opacity: None,
        },
        outline: Some(LineFeaturePaint::default()),
    };
    let spec = spec(vec![
        roads(0, minor, LineJoin::Round),              // a casing
        roads(1, "class == 'minor'", LineJoin::Round), // its fill: the same filter, compiled separately
        roads(2, minor, LineJoin::Miter),              // other joins: other triangles
        late_fill,                                     // not shown at z14–15: builds nothing
        roads(4, "class == 'primary'", LineJoin::Round),
        outlined,
        colored,
    ]);
    let b = builder.build(&spec, &bytes, 14.0).unwrap();
    assert_valid(&b, "shared");
    let range = |layer, part| b.layers.iter().find(|r| r.layer == layer && r.part == part).map(|r| r.indices.clone());
    let casing = range(0, Part::Line).expect("minor roads here");
    assert_eq!(range(1, Part::Line), Some(casing.clone()), "the fill reuses the casing's triangles");
    let mitred = range(2, Part::Line).expect("mitred");
    assert!(mitred.start >= casing.end || mitred.end <= casing.start);
    assert_eq!(range(3, Part::Line), None);
    assert_ne!(range(4, Part::Line), Some(casing.clone()));
    // Fill parts share by filter too, and so do outlines; per-feature paint builds its own vertices.
    assert_eq!(range(6, Part::Outline), range(5, Part::Outline));
    assert!(range(5, Part::Fill).is_some());
    assert_eq!(
        b.layers.iter().find(|r| r.layer == 6 && r.part == Part::Fill).map(|r| r.kind),
        Some(MeshKind::FillPaint)
    );

    // Shared triangles are exactly what building the layer alone gives.
    let alone = builder.build(&spec_of(roads(1, minor, LineJoin::Round)), &bytes, 14.0).unwrap();
    let alone_range = alone.layers[0].indices.clone();
    let triangles = |b: &TileBuckets, r: Range<u32>| -> Vec<[i16; 2]> {
        b.line.indices[r.start as usize..r.end as usize].iter().map(|&i| b.line.vertices[i as usize].pos).collect()
    };
    assert_eq!(triangles(&b, casing), triangles(&alone, alone_range));
}

fn spec_of(layer: LayerBuild) -> BuildSpec {
    spec(vec![layer])
}

#[test]
fn per_feature_fill_paint_goes_into_the_vertices() {
    let bytes = fixture(14, 2608, 5859);
    let mut builder = Builder::new();
    let mut landuse = fill(0, "landuse");
    landuse.kind = LayerBuildKind::Fill {
        paint: FillFeaturePaint {
            color: Some(property(
                "class == 'residential' ? #ff0000 : #00ff00",
                Type::Color,
                Color::from_rgba8(0, 0, 0, 255),
            )),
            opacity: Some(property("class == 'residential' ? 0.5 : 1", Type::Number, 1.0)),
        },
        outline: None,
    };
    let b = builder.build(&spec(vec![landuse]), &bytes, 14.0).unwrap();
    assert_valid(&b, "landuse");
    assert!(b.fill.vertices.is_empty());
    assert_eq!(b.layers[0].kind, MeshKind::FillPaint);
    // Opacity is folded into alpha; neither depends on zoom, so both stops match.
    let red = [[255, 0, 0, 128], [255, 0, 0, 128]];
    let green = [[0, 255, 0, 255], [0, 255, 0, 255]];
    assert!(b.fill_paint.vertices.iter().all(|v| v.color == red || v.color == green));
    assert!(b.fill_paint.vertices.iter().any(|v| v.color == red));
    assert!(b.fill_paint.vertices.iter().any(|v| v.color == green));
    assert!(!spec(vec![fill(0, "landuse")]).samples_zoom());
}

#[test]
fn per_feature_palette_colours_keep_their_tokens() {
    let bytes = fixture(14, 2608, 5859);
    let mut builder = Builder::new();
    let palette: Palette = [
        ("land", Color::from_rgba8(10, 10, 10, 255)),
        ("park", Color::from_rgba8(0, 200, 0, 255)),
        ("water", Color::from_rgba8(0, 0, 200, 255)),
    ]
    .into_iter()
    .collect();
    let landuse = |color: &str| {
        let mut layer = fill(0, "landuse");
        layer.kind = LayerBuildKind::Fill {
            paint: FillFeaturePaint {
                color: Some(property(color, Type::Color, Color::BLACK)),
                opacity: Some(property("class == 'residential' ? 0.5 : 1", Type::Number, 1.0)),
            },
            outline: None,
        };
        layer
    };
    let with = |layer, palette: &Palette| BuildSpec {
        layers: vec![layer],
        palette: Arc::new(palette.clone()),
        ..BuildSpec::default()
    };

    // A chosen token is stored as its slot (park: position 1, slot 2), with the opacity in a white colour.
    let spec = with(landuse("class == 'residential' ? @park : #00ff00"), &palette);
    assert!(!spec.bakes_palette(), "theme switches don't rebuild these tiles");
    let b = builder.build(&spec, &bytes, 14.0).unwrap();
    let park = |v: &&level_geometry::vertex::FillPaintVertex| v.token == [2, 2] && v.color == [[255, 255, 255, 128]; 2];
    let green = |v: &&level_geometry::vertex::FillPaintVertex| v.token == [0, 0] && v.color == [[0, 255, 0, 255]; 2];
    assert!(b.fill_paint.vertices.iter().any(|v| park(&v)) && b.fill_paint.vertices.iter().any(|v| green(&v)));
    assert!(b.fill_paint.vertices.iter().all(|v| park(&v) || green(&v)));

    // Computing with a token bakes the colour of the moment: those tiles are rebuilt when the theme changes.
    let spec = with(landuse("class == 'residential' ? mix(@land, @water, 0.5) : @park"), &palette);
    assert!(spec.bakes_palette());
    let b = builder.build(&spec, &bytes, 14.0).unwrap();
    assert!(b.fill_paint.vertices.iter().any(|v| v.token == [0, 0] && v.color == [[5, 5, 105, 128]; 2]));
    assert!(b.fill_paint.vertices.iter().any(|v| v.token == [2, 2]));

    // So do tokens past the vertex slots, and filters that read the palette.
    let huge: Palette = (0..300).map(|i| (format!("t{i:03}"), Color::from_rgba8(i as u8, 0, 0, 255))).collect();
    let spec = with(landuse("class == 'residential' ? @t299 : @t001"), &huge);
    assert!(spec.bakes_palette());
    let b = builder.build(&spec, &bytes, 14.0).unwrap();
    assert!(b.fill_paint.vertices.iter().all(|v| v.token == [0, 0] || v.token == [2, 2]));
    assert!(b.fill_paint.vertices.iter().any(|v| v.token == [0, 0] && v.color == [[43, 0, 0, 128]; 2]));
    let mut filtered = fill(0, "landuse");
    filtered.filter = Some(expr("@land == #0a0a0a", Type::Bool));
    assert!(with(filtered, &palette).bakes_palette());
    assert!(!with(fill(0, "landuse"), &palette).bakes_palette());
}

#[test]
fn per_feature_line_paint_is_sampled_at_the_zoom_stops() {
    let bytes = fixture(14, 2608, 5859);
    let mut builder = Builder::new();
    let mut roads = line(0, "transportation");
    roads.filter = Some(expr("class in ['primary', 'minor']", Type::Bool));
    roads.kind = LayerBuildKind::Line {
        style: LineStyle::default(),
        paint: LineFeaturePaint {
            // Zoom and feature: sampled at the stops of [14, 15].
            width: Some(property(
                "interpolate(linear, zoom, 14 => class == 'primary' ? 4 : 1, 15 => class == 'primary' ? 8 : 2)",
                Type::Number,
                1.0,
            )),
            offset: Some(property("class == 'primary' ? -1.5 : 0", Type::Number, 0.0)),
            ..LineFeaturePaint::default()
        },
    };
    let spec = spec(vec![roads]);
    assert!(spec.samples_zoom());
    let b = builder.build(&spec, &bytes, 14.0).unwrap();
    assert_valid(&b, "roads");
    assert!(b.line.vertices.is_empty() && !b.line_paint.vertices.is_empty());
    let primary = b.line_paint.vertices.iter().filter(|v| v.width == [64, 128]).count();
    let minor = b.line_paint.vertices.iter().filter(|v| v.width == [16, 32]).count();
    assert!(primary > 0 && minor > 0, "primary {primary}, minor {minor}");
    assert_eq!(primary + minor, b.line_paint.vertices.len());
    // Offsets follow the same features; colours are neutral (white) since they aren't per feature.
    assert!(b.line_paint.vertices.iter().all(|v| (v.width == [64, 128]) == (v.offset == [-24, -24])));
    assert!(b.line_paint.vertices.iter().all(|v| v.color == [[255; 4]; 2] && v.blur == [0, 0]));
}

#[test]
fn missing_layers_and_empty_specs_build_nothing() {
    let bytes = fixture(14, 2608, 5859);
    let mut builder = Builder::new();
    assert!(builder.build(&spec(vec![fill(0, "no-such-layer")]), &bytes, 14.0).unwrap().is_empty());
    assert!(builder.build(&BuildSpec::default(), &bytes, 14.0).unwrap().is_empty());
}

/// A point feature of a synthetic tile: its points, and its `rank` (a whole number) and `kind` (a string).
struct Point<'a> {
    points: &'a [[i32; 2]],
    rank: u32,
    kind: &'a str,
}

/// An MVT tile with one layer, `name`, of point features (and one line string, which circle layers skip).
fn synthetic_tile(name: &str, extent: u32, features: &[Point<'_>]) -> Vec<u8> {
    fn varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push((v as u8) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    fn bytes(out: &mut Vec<u8>, field: u64, bytes: &[u8]) {
        varint(out, (field << 3) | 2);
        varint(out, bytes.len() as u64);
        out.extend_from_slice(bytes);
    }
    fn number(out: &mut Vec<u8>, field: u64, v: u64) {
        varint(out, field << 3);
        varint(out, v);
    }
    fn packed(values: &[u32]) -> Vec<u8> {
        let mut out = Vec::new();
        values.iter().for_each(|&v| varint(&mut out, u64::from(v)));
        out
    }
    // A MoveTo per point from the cursor (zigzag deltas); a line string adds a LineTo.
    let zigzag = |v: i32| ((v << 1) ^ (v >> 31)) as u32;
    let geometry = |points: &[[i32; 2]], line: bool| {
        let mut out = vec![if line { 1 | (1 << 3) } else { 1 | ((points.len() as u32) << 3) }];
        let mut cursor = [0, 0];
        for (i, p) in points.iter().enumerate() {
            if line && i == 1 {
                out.push(2 | (((points.len() - 1) as u32) << 3));
            }
            out.extend([zigzag(p[0] - cursor[0]), zigzag(p[1] - cursor[1])]);
            cursor = *p;
        }
        out
    };
    let mut layer = Vec::new();
    bytes(&mut layer, 1, name.as_bytes());
    let mut values = Vec::new();
    for (i, feature) in features.iter().enumerate() {
        let mut message = Vec::new();
        number(&mut message, 1, i as u64 + 1);
        let (rank, kind) = (2 * i as u32, 2 * i as u32 + 1);
        bytes(&mut message, 2, &packed(&[0, rank, 1, kind]));
        number(&mut message, 3, 1);
        bytes(&mut message, 4, &packed(&geometry(feature.points, false)));
        bytes(&mut layer, 2, &message);
        let mut value = Vec::new();
        number(&mut value, 5, u64::from(feature.rank));
        values.push(value);
        let mut value = Vec::new();
        bytes(&mut value, 1, feature.kind.as_bytes());
        values.push(value);
    }
    let mut line = Vec::new();
    number(&mut line, 3, 2);
    bytes(&mut line, 4, &packed(&geometry(&[[100, 100], [200, 200]], true)));
    bytes(&mut layer, 2, &line);
    bytes(&mut layer, 3, b"rank");
    bytes(&mut layer, 3, b"kind");
    values.iter().for_each(|value| bytes(&mut layer, 4, value));
    number(&mut layer, 5, u64::from(extent));
    number(&mut layer, 15, 2);
    let mut tile = Vec::new();
    bytes(&mut tile, 3, &layer);
    tile
}

/// The centres of the circles built, in draw order.
fn centres(b: &TileBuckets) -> Vec<[i16; 2]> {
    let plain = b.circle.vertices.chunks_exact(4).map(|quad| quad[0].pos);
    plain.chain(b.circle_paint.vertices.chunks_exact(4).map(|quad| quad[0].circle.pos)).collect()
}

fn circle_with(index: u32, paint: CircleFeaturePaint, sort_key: Option<&str>) -> LayerBuild {
    let sort_key = sort_key.map(|key| property(key, Type::Number, 0.0));
    layer(index, "points", LayerBuildKind::Circle { paint, sort_key })
}

#[test]
fn circles_are_built_at_points_inside_the_tile_only() {
    let mut builder = Builder::new();
    let points = |points: &'static [[i32; 2]], kind: &'static str| Point { points, rank: 0, kind };
    let tile = synthetic_tile(
        "points",
        4096,
        &[
            // Both corners of the extent are the tile's own.
            points(&[[0, 0]], "a"),
            points(&[[4095, 4095]], "b"),
            // In the buffer, on every side: the neighbouring tiles build these.
            points(&[[-1, 100]], "c"),
            points(&[[4096, 100]], "d"),
            points(&[[100, -64]], "e"),
            points(&[[2000, 4096]], "f"),
            // A multipoint feature straddling the edge builds only its points inside.
            points(&[[10, 10], [5000, 10], [20, 30]], "g"),
        ],
    );
    let b = builder.build(&spec(vec![circle(3, "points")]), &tile, 14.0).unwrap();
    assert_valid(&b, "synthetic");
    assert_eq!(centres(&b), [[0, 0], [4095, 4095], [10, 10], [20, 30]], "the line string builds nothing");
    assert!(b.circle_paint.vertices.is_empty());
    assert_eq!(b.layers.len(), 1);
    let range = &b.layers[0];
    assert_eq!(
        (range.layer, range.part, range.kind, range.indices.clone()),
        (3, Part::Circle, MeshKind::Circle, 0..24)
    );
    assert_eq!(b.skipped_features, 0);

    // A layer of another extent: tested in its own units, positions scaled to the tile extent.
    let tile = synthetic_tile("points", 512, &[points(&[[511, 0], [512, 0], [0, 511], [-1, 7]], "a")]);
    let b = builder.build(&spec(vec![circle(0, "points")]), &tile, 14.0).unwrap();
    assert_eq!(centres(&b), [[4088, 0], [0, 4088]]);
    // Filters apply per feature.
    let mut filtered = circle(0, "points");
    filtered.filter = Some(expr("kind == 'b'", Type::Bool));
    let tile = synthetic_tile("points", 4096, &[points(&[[1, 2]], "a"), points(&[[3, 4]], "b")]);
    assert_eq!(centres(&builder.build(&spec(vec![filtered]), &tile, 14.0).unwrap()), [[3, 4]]);
}

#[test]
fn circles_are_ordered_by_sort_key_then_feature_order() {
    let mut builder = Builder::new();
    // Five features left to right, 100 units apart.
    let ranks = [3, 1, 2, 1, 0];
    let spots: Vec<[i32; 2]> = (0..ranks.len() as i32).map(|x| [100 * (x + 1), 50]).collect();
    let features: Vec<Point> = spots
        .iter()
        .zip(ranks)
        .map(|(spot, rank)| Point { points: std::slice::from_ref(spot), rank, kind: "a" })
        .collect();
    let tile = synthetic_tile("points", 4096, &features);
    let at = |x: i16| [x, 50];

    // Lower keys first (below); equal keys keep feature order (features 1 and 3).
    let b = builder.build(&spec(vec![circle_with(0, CircleFeaturePaint::default(), Some("rank"))]), &tile, 14.0);
    assert_eq!(centres(&b.unwrap()), [at(500), at(200), at(400), at(300), at(100)]);
    // With per-feature paint too, whose vertices follow their circles.
    let paint =
        CircleFeaturePaint { radius: Some(property("rank + 1", Type::Number, 5.0)), ..CircleFeaturePaint::default() };
    let b = builder.build(&spec(vec![circle_with(0, paint, Some("-rank"))]), &tile, 14.0).unwrap();
    assert_valid(&b, "sorted paint");
    assert_eq!(centres(&b), [at(100), at(300), at(200), at(400), at(500)]);
    let radii: Vec<u16> = b.circle_paint.vertices.chunks_exact(4).map(|quad| quad[0].radius[0]).collect();
    assert_eq!(radii, [64, 48, 32, 32, 16], "rank + 1 dp, in 1/16 dp");
    // Without a key, feature order.
    let b = builder.build(&spec(vec![circle(0, "points")]), &tile, 14.0).unwrap();
    assert_eq!(centres(&b), [at(100), at(200), at(300), at(400), at(500)]);
}

#[test]
fn per_feature_circle_paint_goes_into_the_vertices() {
    let mut builder = Builder::new();
    let tile = synthetic_tile(
        "points",
        4096,
        &[Point { points: &[[10, 20]], rank: 2, kind: "big" }, Point { points: &[[30, 40]], rank: 1, kind: "small" }],
    );
    let palette: Palette = [("accent", Color::from_rgba8(0, 0, 200, 255))].into_iter().collect();
    let paint = CircleFeaturePaint {
        radius: Some(property("kind == 'big' ? 10 : 4", Type::Number, 5.0)),
        color: Some(property("kind == 'big' ? @accent : #ff0000", Type::Color, Color::BLACK)),
        opacity: Some(property("kind == 'big' ? 0.5 : 1", Type::Number, 1.0)),
        // Zoom and feature: sampled at the stops of [14, 15].
        stroke_width: Some(property("interpolate(linear, zoom, 14 => rank, 15 => rank * 2)", Type::Number, 0.0)),
        stroke_color: Some(property("kind == 'big' ? #00ff00 : #0000ff", Type::Color, Color::BLACK)),
        stroke_opacity: None,
        blur: Some(property("rank / 4", Type::Number, 0.0)),
        shadow_color: Some(property("kind == 'big' ? #00000080 : #00000040", Type::Color, Color::BLACK)),
        shadow_blur: Some(property("rank * 3", Type::Number, 4.0)),
        shadow_offset: Some(property("[rank, -rank * 1.5]", Type::number_array(Some(2)), [0.0, 1.0])),
    };
    let layer = circle_with(0, paint, None);
    let tokens = BuildSpec { layers: vec![layer], palette: Arc::new(palette), ..BuildSpec::default() };
    assert!(tokens.samples_zoom(), "the stroke width depends on zoom and data");
    assert!(!tokens.bakes_palette(), "a token chosen per feature stays a token");
    let b = builder.build(&tokens, &tile, 14.0).unwrap();
    assert_valid(&b, "circle paint");
    assert!(b.circle.vertices.is_empty());
    assert_eq!(b.layers[0].kind, MeshKind::CirclePaint);
    let [big, small] =
        [0, 4].map(|i| CirclePaintVertex { circle: CircleVertex::default(), ..b.circle_paint.vertices[i] });
    let expected_big = CirclePaintVertex {
        circle: CircleVertex::default(),
        // The accent token (slot 1) with the opacity in a white colour.
        color: [[255, 255, 255, 128]; 2],
        token: [1, 1],
        stroke_color: [[0, 255, 0, 255]; 2],
        stroke_token: [0, 0],
        shadow_color: [[0, 0, 0, 128]; 2],
        shadow_token: [0, 0],
        radius: [160, 160],
        stroke_width: [32, 64],
        blur: [32768, 32768],
        shadow_blur: [96, 96],
        shadow_offset: [[32, -48]; 2],
    };
    assert_eq!(big, expected_big);
    let expected_small = CirclePaintVertex {
        color: [[255, 0, 0, 255]; 2],
        token: [0, 0],
        stroke_color: [[0, 0, 255, 255]; 2],
        shadow_color: [[0, 0, 0, 64]; 2],
        radius: [64, 64],
        stroke_width: [16, 32],
        blur: [16384, 16384],
        shadow_blur: [48, 48],
        shadow_offset: [[16, -24]; 2],
        ..expected_big
    };
    assert_eq!(small, expected_small);
    // Every corner of a circle carries its feature's paint.
    assert!(
        b.circle_paint.vertices[..4].iter().all(|v| CirclePaintVertex { circle: CircleVertex::default(), ..*v } == big)
    );

    // Properties that aren't per feature are neutral in the vertices: white, 1 dp multipliers, nothing added.
    let only_radius =
        CircleFeaturePaint { radius: Some(property("rank", Type::Number, 5.0)), ..CircleFeaturePaint::default() };
    let b = builder.build(&spec(vec![circle_with(0, only_radius, None)]), &tile, 14.0).unwrap();
    let v = b.circle_paint.vertices[0];
    assert_eq!((v.color, v.stroke_color, v.shadow_color), ([[255; 4]; 2], [[255; 4]; 2], [[255; 4]; 2]));
    assert_eq!(
        (v.radius, v.stroke_width, v.blur, v.shadow_blur, v.shadow_offset),
        ([32, 32], [16, 16], [0, 0], [0, 0], [[0; 2]; 2])
    );
}

#[test]
fn circle_layers_come_from_the_style() {
    let style = level_style::Style::from_jsonc(
        r##"{
          "version": 1,
          "sources": { "base": { "type": "vector", "tiles": ["https://t/{z}/{x}/{y}.pbf"] } },
          "colors": { "pin": "#d6336c" },
          "layers": [
            { "id": "plain", "type": "circle", "source": "base", "source_layer": "poi", "radius": 6,
              "color": "@pin", "shadow": { "blur": 3 }, "sort_key": 2 },
            { "id": "data", "type": "circle", "source": "base", "source_layer": "poi",
              "radius": "interpolate(linear, zoom, 10 => rank, 16 => rank * 2)", "shadow": { "offset": "[0, rank]" },
              "sort_key": "rank" }
          ]
        }"##,
    )
    .unwrap();
    let spec = BuildSpec::for_source(&style, "base", Arc::new(style.palette(None)));
    let [plain, data] = &spec.layers[..] else { panic!("two circle layers: {:?}", spec.layers) };
    let LayerBuildKind::Circle { paint, sort_key } = &plain.kind else { panic!("{plain:?}") };
    assert!(paint.is_empty(), "nothing per feature: the plain format");
    assert!(sort_key.is_none(), "a constant key keeps feature order");
    let LayerBuildKind::Circle { paint, sort_key } = &data.kind else { panic!("{data:?}") };
    assert!(paint.radius.is_some() && paint.shadow_offset.is_some() && paint.shadow_color.is_none());
    assert!(sort_key.is_some());
    assert!(data.samples_zoom() && !plain.samples_zoom());
    assert!(!spec.bakes_palette());
}

#[test]
fn circles_of_neighbouring_tiles_are_built_once() {
    // Every point of interest in the 4 × 4 block of fixtures, by id and position in z14 units across the block. Each
    // tile has those in its buffer too, which its neighbours build.
    let origin = [2607 * EXTENT as i64, 5858 * EXTENT as i64];
    let block = 0..4 * EXTENT as i64;
    let mut wanted: HashSet<(u64, [i64; 2])> = HashSet::new();
    let mut geometry = level_mvt::Geometry::new();
    let fixtures = z14_fixtures();
    for ((x, y), bytes) in &fixtures {
        let tile = level_mvt::Tile::parse(bytes).unwrap();
        let layer = tile.layer("poi").unwrap().expect("POIs");
        assert_eq!(layer.extent(), EXTENT);
        for feature in layer.features() {
            let feature = feature.unwrap();
            if feature.geom_type() != level_mvt::GeomType::Point {
                continue;
            }
            feature.geometry(&mut geometry).unwrap();
            for &[px, py] in geometry.points() {
                let world = [
                    i64::from(*x) * EXTENT as i64 + i64::from(px) - origin[0],
                    i64::from(*y) * EXTENT as i64 + i64::from(py) - origin[1],
                ];
                if block.contains(&world[0]) && block.contains(&world[1]) {
                    wanted.insert((feature.id().expect("an id"), world));
                }
            }
        }
    }
    let mut builder = Builder::new();
    let mut built: Vec<[i64; 2]> = Vec::new();
    for ((x, y), bytes) in &fixtures {
        let b = builder.build(&spec(vec![circle(0, "poi")]), bytes, 14.0).unwrap();
        built.extend(centres(&b).iter().map(|&[px, py]| {
            [
                i64::from(*x) * EXTENT as i64 + i64::from(px) - origin[0],
                i64::from(*y) * EXTENT as i64 + i64::from(py) - origin[1],
            ]
        }));
    }
    let mut wanted: Vec<[i64; 2]> = wanted.into_iter().map(|(_, world)| world).collect();
    wanted.sort_unstable();
    built.sort_unstable();
    assert!(wanted.len() > 500, "{} points of interest", wanted.len());
    assert_eq!(built, wanted, "each point once: none lost, none doubled");
}

#[test]
fn garbage_never_panics() {
    let mut builder = Builder::new();
    let spec = base_style();
    let real = fixture(14, 2608, 5859);
    // Truncations and bit flips of a real tile.
    for cut in (0..real.len()).step_by(997) {
        if let Ok(b) = builder.build(&spec, &real[..cut], 14.0) {
            assert_valid(&b, "truncated");
        }
    }
    let mut state = 0x2545_F491_4F6C_DD1D_u64;
    for _ in 0..200 {
        let mut bytes = real.clone();
        for _ in 0..8 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let i = (state % bytes.len() as u64) as usize;
            bytes[i] ^= (state >> 32) as u8;
        }
        if let Ok(b) = builder.build(&spec, &bytes, 14.0) {
            assert_valid(&b, "corrupted");
        }
    }
}
