use level_mvt::{GeomType, LayerWriter, TileWriter, Value};
use level_style::{GeometryType, Style};

use super::*;

/// A tile with, in layer `shapes`: a park (a square with a square hole), a lake, a road across the tile and a café.
fn tile() -> Vec<u8> {
    let mut layer = LayerWriter::new("shapes");
    let mut park = layer.feature(GeomType::Polygon);
    park.set_id(1);
    park.property("class", Value::String("park"));
    park.property("area", Value::Double(2.5));
    park.ring(&[[1000, 1000], [2000, 1000], [2000, 2000], [1000, 2000]], true);
    park.ring(&[[1400, 1400], [1600, 1400], [1600, 1600], [1400, 1600]], false);
    park.finish();
    let mut lake = layer.feature(GeomType::Polygon);
    lake.set_id(2);
    lake.property("class", Value::String("lake"));
    lake.ring(&[[2500, 1000], [3500, 1000], [3500, 2000], [2500, 2000]], true);
    lake.finish();
    let mut road = layer.feature(GeomType::LineString);
    road.set_id(3);
    road.property("class", Value::String("road"));
    road.property("lanes", Value::UInt(2));
    road.line(&[[0, 3000], [4096, 3000]]);
    road.finish();
    let mut cafe = layer.feature(GeomType::Point);
    cafe.set_id(4);
    cafe.property("class", Value::String("cafe"));
    cafe.property("open", Value::Bool(true));
    cafe.points(&[[3000, 3500]]);
    cafe.finish();
    let mut tile = TileWriter::new();
    tile.push_layer(&layer);
    tile.finish()
}

fn style() -> Style {
    Style::from_jsonc(
        r#"{
          "version": 1,
          "sources": { "base": { "type": "vector", "tiles": ["https://t/{z}/{x}/{y}.pbf"] } },
          "layers": [
            { "id": "parks", "type": "fill", "source": "base", "source_layer": "shapes", "filter": "class == 'park'" },
            { "id": "roads", "type": "line", "source": "base", "source_layer": "shapes", "width": 10,
              "offset": "lanes * 2" },
            { "id": "cafes", "type": "circle", "source": "base", "source_layer": "shapes", "radius": 5,
              "stroke_width": 1 },
            { "id": "labels", "type": "symbol", "source": "base", "source_layer": "shapes", "text": "class" }
          ]
        }"#,
    )
    .unwrap()
}

/// The features `style`'s layers hit at `area`, two tile units a px, as (layer, id).
fn hits(area: QueryArea) -> Vec<(u32, Option<u64>)> {
    full_hits(area).into_iter().map(|hit| (hit.layer, hit.id)).collect()
}

fn full_hits(area: QueryArea) -> Vec<QueryHit> {
    let style = style();
    let palette = style.palette(None);
    let layers: Vec<QueryLayer<'_>> =
        (0u32..).zip(style.layers()).filter_map(|(i, layer)| QueryLayer::from_style_layer(i, layer)).collect();
    let cx = QueryContext { filter_zoom: 14.0, zoom: 14.0, units_per_px: 2.0, palette: &palette };
    let mut out = Vec::new();
    query_tile(&tile(), &layers, &area, &cx, &mut out).unwrap();
    out
}

fn point(x: f64, y: f64, radius: f64) -> QueryArea {
    QueryArea::Point { center: [x, y], radius }
}

#[test]
fn symbol_and_background_layers_are_left_to_the_runtime() {
    let style = style();
    let kinds: Vec<bool> = style.layers().iter().map(|l| QueryLayer::from_style_layer(0, l).is_some()).collect();
    assert_eq!(kinds, [true, true, true, false]);
}

#[test]
fn fills_are_hit_inside_and_not_in_their_holes() {
    assert_eq!(hits(point(1200.0, 1200.0, 0.0)), [(0, Some(1))]);
    assert_eq!(hits(point(1500.0, 1500.0, 0.0)), [], "in the hole");
    // `roads` draws the park's rings too, and those are within reach as well.
    assert_eq!(hits(point(1500.0, 1500.0, 150.0)), [(0, Some(1)), (1, Some(1))], "the hole's edge is within reach");
    assert_eq!(hits(point(900.0, 1500.0, 0.0)), [], "outside");
    assert_eq!(hits(point(900.0, 1500.0, 100.0)), [(0, Some(1)), (1, Some(1))], "touching the edge");
    // 105 units from the edge: within the outline's 10 (the park has no lanes, so no offset) and the query's 100,
    // not the query's alone.
    assert_eq!(hits(point(895.0, 1500.0, 100.0)), [(1, Some(1))], "near enough the outline, not the fill");
}

#[test]
fn filters_leave_out_what_the_layer_doesnt_draw() {
    assert_eq!(hits(point(3000.0, 1500.0, 0.0)), [], "the lake isn't a park");
}

#[test]
fn lines_are_hit_within_half_their_width_and_their_offset() {
    // 10 px wide and 4 px over (two lanes), at 2 units a px: 18 units either side of the line.
    assert_eq!(hits(point(500.0, 3017.0, 0.0)), [(1, Some(3))]);
    assert_eq!(hits(point(500.0, 2983.0, 0.0)), [(1, Some(3))]);
    assert_eq!(hits(point(500.0, 3019.0, 0.0)), []);
    assert_eq!(hits(point(500.0, 3025.0, 7.0)), [(1, Some(3))], "the query's own radius counts too");
}

#[test]
fn polygon_rings_are_lines_to_line_layers() {
    // The park's outline, and the lake's: `roads` has no filter.
    assert_eq!(hits(point(1000.0, 1700.0, 0.0)), [(0, Some(1)), (1, Some(1))]);
    assert_eq!(hits(point(2500.0, 1700.0, 0.0)), [(1, Some(2))]);
}

#[test]
fn circles_are_hit_within_their_radius_and_stroke() {
    // Radius 5 and stroke 1: 12 units.
    assert_eq!(hits(point(3012.0, 3500.0, 0.0)), [(2, Some(4))]);
    assert_eq!(hits(point(3013.0, 3500.0, 0.0)), []);
}

#[test]
fn boxes_hit_what_they_overlap() {
    let area = |x0: f64, y0: f64, x1: f64, y1: f64| QueryArea::Polygon(vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]);
    // Across the road and around the café.
    assert_eq!(hits(area(2900.0, 2900.0, 3100.0, 3600.0)), [(1, Some(3)), (2, Some(4))]);
    // Inside the park's hole, further than a road's reach from its edge: nothing.
    assert_eq!(hits(area(1450.0, 1450.0, 1550.0, 1550.0)), []);
    // Over the hole's edge.
    assert_eq!(hits(area(1350.0, 1450.0, 1450.0, 1550.0)), [(0, Some(1)), (1, Some(1))]);
    // A box round the whole park, touching no edge: its corners are all outside, but the park's are inside it.
    assert_eq!(hits(area(900.0, 900.0, 2100.0, 2100.0)), [(0, Some(1)), (1, Some(1))]);
    // Turned: a diamond whose corners miss the park, whose edges cross it.
    let diamond = QueryArea::Polygon(vec![[1500.0, 700.0], [2300.0, 1500.0], [1500.0, 2300.0], [700.0, 1500.0]]);
    assert_eq!(hits(diamond), [(0, Some(1)), (1, Some(1))]);
}

#[test]
fn hits_carry_their_properties_as_json() {
    let [park] = &full_hits(point(1200.0, 1200.0, 0.0))[..] else { panic!("one hit") };
    assert_eq!(park.geometry, GeometryType::Polygon);
    assert_eq!(park.feature, 0);
    assert_eq!(serde_json::Value::Object(park.properties.clone()), serde_json::json!({ "class": "park", "area": 2.5 }));
    let [road] = &full_hits(point(10.0, 3000.0, 0.0))[..] else { panic!("one hit") };
    assert_eq!(road.properties["lanes"], serde_json::json!(2), "whole numbers stay whole");
    assert_eq!(road.geometry, GeometryType::Line);
    let [cafe] = &full_hits(point(3000.0, 3500.0, 0.0))[..] else { panic!("one hit") };
    assert_eq!(cafe.properties["open"], serde_json::json!(true));
    assert_eq!(cafe.geometry, GeometryType::Point);
}

#[test]
fn hits_carry_what_they_cover() {
    let everything = QueryArea::Polygon(vec![[0.0, 0.0], [4096.0, 0.0], [4096.0, 4096.0], [0.0, 4096.0]]);
    let bounds: Vec<(u32, [f64; 4])> = full_hits(everything).into_iter().map(|hit| (hit.layer, hit.bounds)).collect();
    assert_eq!(
        bounds,
        [
            // The park as drawn. Line layer `roads` draws the outlines 5 px (10 units) out, and the road, with its
            // two lanes, 9 px (5 + 4 over): 18 units. The café its radius and stroke: 12.
            (0, [1000.0, 1000.0, 2000.0, 2000.0]),
            (1, [990.0, 990.0, 2010.0, 2010.0]),
            (1, [2490.0, 990.0, 3510.0, 2010.0]),
            (1, [-18.0, 2982.0, 4114.0, 3018.0]),
            (2, [2988.0, 3488.0, 3012.0, 3512.0]),
        ]
    );
}

#[test]
fn a_symbols_feature_is_read_by_its_position() {
    let (id, geometry, properties) = tile_feature(&tile(), "shapes", 3).unwrap();
    assert_eq!((id, geometry), (Some(4), GeometryType::Point));
    assert_eq!(properties["class"], serde_json::json!("cafe"));
    assert!(tile_feature(&tile(), "shapes", 4).is_none());
    assert!(tile_feature(&tile(), "nothing", 0).is_none());
}

#[test]
fn geometry_helpers() {
    let square = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
    assert!(ring_contains(&square, [5.0, 5.0]));
    assert!(!ring_contains(&square, [15.0, 5.0]));
    assert!(convex_contains(&square, [10.0, 5.0]), "on an edge");
    let mut reversed = square;
    reversed.reverse();
    assert!(convex_contains(&reversed, [5.0, 5.0]), "either way round");
    assert_eq!(segment_distance([5.0, 3.0], [0.0, 0.0], [10.0, 0.0]), 3.0);
    assert_eq!(segment_distance([13.0, 4.0], [0.0, 0.0], [10.0, 0.0]), 5.0, "past the end");
    assert_eq!(segment_distance([1.0, 1.0], [0.0, 0.0], [0.0, 0.0]), 2f64.sqrt(), "a point");
    assert!(segments_cross([0.0, 0.0], [10.0, 10.0], [0.0, 10.0], [10.0, 0.0]));
    assert!(segments_cross([0.0, 0.0], [10.0, 0.0], [10.0, 0.0], [10.0, 5.0]), "touching ends");
    assert!(!segments_cross([0.0, 0.0], [10.0, 0.0], [0.0, 1.0], [10.0, 1.0]));
    assert_eq!(segments_distance([0.0, 0.0], [10.0, 0.0], [0.0, 1.0], [10.0, 1.0]), 1.0);
    assert_eq!(number(f64::NAN), serde_json::Value::Null);
}
