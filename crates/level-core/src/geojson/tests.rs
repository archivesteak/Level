//! The index end to end: tiles as the decoder reads them, clusters and their queries.

use level_mvt::{GeomType, Geometry, Tile, Value as MvtValue};
use level_style::{ClusterOp, Expression, Type};
use serde_json::{Value, json};

use super::*;

/// A tile's features as (id, type, properties, geometry).
type Decoded = Vec<(Option<u64>, GeomType, Vec<(String, String)>, Geometry)>;

fn decode(bytes: &[u8]) -> Decoded {
    let tile = Tile::parse(bytes).unwrap();
    assert_eq!(tile.layer_names().collect::<Vec<_>>(), [""]);
    let layer = tile.layer("").unwrap().unwrap();
    assert_eq!(layer.extent(), EXTENT);
    layer
        .features()
        .map(|f| {
            let f = f.unwrap();
            let properties = f.properties().map(|(k, v)| (k.to_owned(), format!("{v:?}"))).collect();
            let mut geometry = Geometry::new();
            f.geometry(&mut geometry).unwrap();
            (f.id(), f.geom_type(), properties, geometry)
        })
        .collect()
}

fn point(id: Value, lng: f64, lat: f64, properties: Value) -> Value {
    json!({ "type": "Feature", "id": id, "geometry": { "type": "Point", "coordinates": [lng, lat] }, "properties": properties })
}

fn collection(features: Vec<Value>) -> Value {
    json!({ "type": "FeatureCollection", "features": features })
}

/// The tile of zoom `z` holding `[lng, lat]`.
fn tile_of(z: u8, lng: f64, lat: f64) -> (u32, u32) {
    let p = level_geo::MercatorPoint::from_lng_lat(level_geo::LngLat::new(lng, lat));
    let n = f64::from(z).exp2();
    ((p.x * n) as u32, (p.y * n) as u32)
}

#[test]
fn features_keep_their_order_ids_and_properties() {
    let data = collection(vec![
        json!({ "type": "Feature", "id": "road-1", "properties": { "class": "primary", "lanes": 2 },
                "geometry": { "type": "LineString", "coordinates": [[-0.5, 0.5], [0.5, -0.5]] } }),
        point(json!(5), 0.1, 0.1, json!({ "name": "Café", "rank": -1.5, "open": true, "tags": ["a"] })),
        json!({ "type": "Feature", "id": 6, "properties": null,
                "geometry": { "type": "Polygon", "coordinates": [[[-1, -1], [1, -1], [1, 1], [-1, 1], [-1, -1]]] } }),
        json!({ "type": "Feature", "id": 7,
                "geometry": { "type": "MultiPoint", "coordinates": [[0.2, 0.2], [0.3, 0.3]] } }),
    ]);
    let index = GeoJsonIndex::new(&data, &GeoJsonOptions::default()).unwrap();
    assert_eq!((index.feature_count(), index.skipped()), (4, 0));
    let features = decode(&index.tile(8, 128, 127).unwrap());
    let summary: Vec<(Option<u64>, GeomType)> = features.iter().map(|f| (f.0, f.1)).collect();
    let road = feature_key(&FeatureId::from("road-1"));
    assert_eq!(
        summary,
        [
            (Some(road), GeomType::LineString),
            (Some(5), GeomType::Point),
            (Some(6), GeomType::Polygon),
            (Some(7), GeomType::Point)
        ]
    );
    assert_eq!(index.feature_id(road), FeatureId::from("road-1"));
    assert_eq!(index.feature_id(5), FeatureId::Unsigned(5));
    assert_eq!(features[0].2, [("class".into(), "String(\"primary\")".into()), ("lanes".into(), "UInt(2)".into())]);
    // In key order (JSON objects don't keep theirs).
    assert_eq!(
        features[1].2,
        [
            ("name".into(), "String(\"Café\")".into()),
            ("open".into(), "Bool(true)".into()),
            ("rank".into(), "Double(-1.5)".into()),
            ("tags".into(), "String(\"[\\\"a\\\"]\")".into()),
        ]
    );
    assert!(features[2].2.is_empty());
    assert_eq!(features[3].3.points().len(), 2, "a MultiPoint is one feature");
    // The polygon's exterior ring is clockwise in tile coordinates.
    let polygon = features[2].3.polygons().next().unwrap();
    assert_eq!(polygon.exterior().len(), 4);
}

#[test]
fn a_line_across_a_tile_border_meets_itself() {
    // A horizontal line crossing the border between z4 tiles 7 and 8 (the prime meridian).
    let data = json!({ "type": "LineString", "coordinates": [[-10.0, 10.0], [10.0, 10.0]] });
    let options = GeoJsonOptions { buffer: 64.0, ..GeoJsonOptions::default() };
    let index = GeoJsonIndex::new(&data, &options).unwrap();
    let (_, y) = tile_of(4, 0.0, 10.0);
    let west = decode(&index.tile(4, 7, y).unwrap());
    let east = decode(&index.tile(4, 8, y).unwrap());
    let (w, e) = (west[0].3.points(), east[0].3.points());
    // Each runs into the other's tile by the buffer (64 dp = 512 units), at the same height.
    assert_eq!(w.last().unwrap()[0], EXTENT as i32 + 512);
    assert_eq!(e.first().unwrap()[0], -512);
    assert_eq!(w.last().unwrap()[1], e.first().unwrap()[1]);
    // Where both have it (the border), the positions agree exactly.
    let at_border = |line: &[[i32; 2]], x: i32| line.iter().any(|p| p[0] == x);
    assert!(at_border(w, EXTENT as i32) || w.len() == 2);
    assert!(at_border(e, 0) || e.len() == 2);
    // Tiles away from the line are empty.
    assert!(index.tile(4, 0, 0).is_none());
    assert!(index.tile(19, 0, 0).is_none(), "beyond the maximum zoom");
}

#[test]
fn simplification_follows_the_zoom() {
    // A zigzag with 1.1 m teeth along 1.1 km, in one z14 tile. The tolerance (0.375 dp) is 1.8 m at z14 and 3.6 m at
    // z13, so it's straight up to z13, and all there at z14, the maximum zoom, which isn't simplified.
    let coordinates: Vec<[f64; 2]> =
        (0..=100).map(|i| [0.001 + f64::from(i) * 0.0001, 0.005 + if i % 2 == 0 { 0.0 } else { 0.00001 }]).collect();
    let data = json!({ "type": "LineString", "coordinates": coordinates });
    let index = GeoJsonIndex::new(&data, &GeoJsonOptions { max_zoom: 14, ..GeoJsonOptions::default() }).unwrap();
    let points_at = |z: u8| -> usize {
        let (x, y) = tile_of(z, 0.006, 0.005);
        let features = decode(&index.tile(z, x, y).unwrap());
        assert_eq!(features.len(), 1);
        features[0].3.points().len()
    };
    for z in [8, 13] {
        assert_eq!(points_at(z), 2, "z{z}: straight");
    }
    assert_eq!(points_at(14), 101, "every point at the maximum zoom");
    // At z4 the tolerance is 1.8 km: the whole line is shorter, so it's dropped.
    let (x, y) = tile_of(4, 0.006, 0.005);
    assert!(index.tile(4, x, y).is_none());
    // A tolerance of 0 keeps what the tile grid can show: at z13, teeth under half a tile unit round away.
    let exact = GeoJsonIndex::new(&data, &GeoJsonOptions { max_zoom: 14, tolerance: 0.0, ..GeoJsonOptions::default() });
    let exact = exact.unwrap();
    let (x, y) = tile_of(13, 0.006, 0.005);
    let features = decode(&exact.tile(13, x, y).unwrap());
    assert!(features[0].3.points().len() > 50, "{}", features[0].3.points().len());
}

#[test]
fn features_near_the_antimeridian_show_on_both_sides() {
    let data = collection(vec![
        point(json!(1), 179.99, 0.0, json!({})),
        json!({ "type": "Feature", "id": 2,
                "geometry": { "type": "LineString", "coordinates": [[179.0, 1.0], [181.0, 1.0]] } }),
    ]);
    let index = GeoJsonIndex::new(&data, &GeoJsonOptions::default()).unwrap();
    let (_, y) = tile_of(3, 0.0, 0.5);
    // The westernmost z3 tile has the point and the line in its western buffer, and the line in the tile.
    let west = decode(&index.tile(3, 0, y).unwrap());
    let ids: Vec<Option<u64>> = west.iter().map(|f| f.0).collect();
    assert_eq!(ids, [Some(1), Some(2)]);
    assert!(west[0].3.points()[0][0] < 0);
    assert!(west[1].3.points().iter().any(|p| p[0] > 0), "the line crosses into the tile: {:?}", west[1].3.points());
    let east = decode(&index.tile(3, 7, y).unwrap());
    assert!(east.iter().all(|f| f.3.points().iter().all(|p| p[0] > 0)));
    assert_eq!(east.len(), 2);
}

fn clustered(radius: f64, max_zoom: u8, aggregates: Vec<ClusterAggregate>) -> GeoJsonOptions {
    GeoJsonOptions { cluster: Some(ClusterOptions { radius, max_zoom, aggregates }), ..GeoJsonOptions::default() }
}

fn aggregate(name: &str, op: ClusterOp, value: &str) -> ClusterAggregate {
    let ty = if op.is_boolean() { Type::Bool } else { Type::Number };
    ClusterAggregate { name: name.into(), op, value: Expression::compile(value, ty).unwrap() }
}

#[test]
fn clusters_and_their_queries() {
    // Three points close together (about 100 m apart) and one far away, plus a line that is never clustered.
    let data = collection(vec![
        point(json!("a"), -122.680, 45.520, json!({ "count": 2, "severity": 3, "status": "open" })),
        point(json!("b"), -122.681, 45.521, json!({ "count": 5, "severity": 1, "status": "closed" })),
        point(json!("c"), -122.679, 45.519, json!({ "count": "x", "severity": 7, "status": "closed" })),
        point(json!("d"), -100.0, 40.0, json!({ "count": 1 })),
        json!({ "type": "Feature", "id": "l", "geometry": { "type": "LineString", "coordinates": [[-122.7, 45.5], [-122.6, 45.6]] } }),
    ]);
    let aggregates = vec![
        aggregate("total", ClusterOp::Sum, "count"),
        aggregate("worst", ClusterOp::Max, "severity"),
        aggregate("least", ClusterOp::Min, "severity"),
        aggregate("any_open", ClusterOp::Any, "status == 'open'"),
        aggregate("all_open", ClusterOp::All, "status == 'open'"),
    ];
    let index = GeoJsonIndex::new(&data, &clustered(50.0, 16, aggregates)).unwrap();
    let (x, y) = tile_of(10, -122.68, 45.52);
    let features = decode(&index.tile(10, x, y).unwrap());
    let cluster = features.iter().find(|f| f.1 == GeomType::Point).unwrap();
    assert_eq!(cluster.0, None, "clusters have no feature id");
    let property = |name: &str| cluster.2.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
    assert_eq!(property("cluster"), Some("Bool(true)"));
    assert_eq!(property("point_count"), Some("UInt(3)"));
    assert_eq!(property("point_count_abbreviated"), Some("String(\"3\")"));
    assert_eq!(property("total"), Some("Double(7.0)"), "the failing value doesn't count");
    assert_eq!(property("worst"), Some("Double(7.0)"));
    assert_eq!(property("least"), Some("Double(1.0)"));
    assert_eq!(property("any_open"), Some("Bool(true)"));
    assert_eq!(property("all_open"), Some("Bool(false)"));
    assert!(features.iter().any(|f| f.1 == GeomType::LineString), "lines pass through");
    let Some(cluster_id) =
        property("cluster_id").and_then(|v| v.strip_prefix("UInt(")?.strip_suffix(')')?.parse().ok())
    else {
        panic!("cluster_id: {:?}", property("cluster_id"));
    };

    // Tap to zoom: from the expansion zoom, the tiles show its children.
    let zoom = index.expansion_zoom(cluster_id).unwrap();
    let children = index.children(cluster_id).unwrap();
    assert!(children.len() >= 2);
    let count: u64 =
        children.iter().map(|c| if c.is_cluster() { c.properties["point_count"].as_u64().unwrap() } else { 1 }).sum();
    assert_eq!(count, 3);
    for z in 10..zoom {
        let (x, y) = tile_of(z, -122.68, 45.52);
        let shown = decode(&index.tile(z, x, y).unwrap());
        assert!(
            shown.iter().any(|f| f.2.iter().any(|(k, v)| k == "cluster_id" && *v == format!("UInt({cluster_id})")))
        );
    }
    let (x, y) = tile_of(zoom, -122.68, 45.52);
    let shown = decode(&index.tile(zoom, x, y).unwrap());
    assert!(!shown.iter().any(|f| f.2.iter().any(|(k, v)| k == "cluster_id" && *v == format!("UInt({cluster_id})"))));
    // Beyond the clustering's maximum zoom, every point shows (each in its own tile, not counting buffers).
    let mut ids: Vec<FeatureId> = Vec::new();
    for [lng, lat] in [[-122.680, 45.520], [-122.681, 45.521], [-122.679, 45.519]] {
        let (x, y) = tile_of(17, lng, lat);
        let deep = decode(&index.tile(17, x, y).unwrap());
        let inside = |f: &&(Option<u64>, GeomType, _, Geometry)| {
            f.1 == GeomType::Point && f.3.points()[0].iter().all(|v| (0..EXTENT as i32).contains(v))
        };
        ids.extend(deep.iter().filter(inside).map(|f| index.feature_id(f.0.unwrap())));
    }
    ids.sort_by_key(ToString::to_string);
    ids.dedup();
    assert_eq!(ids, [FeatureId::from("a"), FeatureId::from("b"), FeatureId::from("c")]);

    // Leaves page through the points, in child order.
    let leaves = index.leaves(cluster_id, 10, 0).unwrap();
    let mut names: Vec<String> = leaves.iter().map(|l| l.id.as_ref().unwrap().to_string()).collect();
    names.sort();
    assert_eq!(names, ["a", "b", "c"]);
    let first = index.leaves(cluster_id, 2, 0).unwrap();
    let rest = index.leaves(cluster_id, 2, 2).unwrap();
    assert_eq!((first.len(), rest.len()), (2, 1));
    let paged: Vec<_> = first.iter().chain(&rest).map(|l| l.id.clone()).collect();
    assert_eq!(paged, leaves.iter().map(|l| l.id.clone()).collect::<Vec<_>>());
    assert!(leaves.iter().all(|l| l.properties.contains_key("count") && !l.is_cluster()));
    assert!(leaves.iter().any(|l| l.position == [-122.681, 45.521]), "positions as given");
    let geojson = leaves[0].to_geojson();
    assert_eq!(geojson["type"], "Feature");
    assert_eq!(geojson["geometry"]["type"], "Point");

    // Unknown clusters, and sources that don't cluster.
    assert_eq!(index.expansion_zoom(9_999), None);
    assert_eq!(index.children(9_999), None);
    assert_eq!(index.leaves(9_999, 1, 0), None);
    let plain = GeoJsonIndex::new(&data, &GeoJsonOptions::default()).unwrap();
    assert_eq!(plain.expansion_zoom(0), None);
}

#[test]
fn clusters_merge_level_by_level() {
    // A grid of 10 × 10 points 0.01° apart: one cluster at low zooms, all points at high ones.
    let features: Vec<Value> = (0..100)
        .map(|i| point(json!(i), f64::from(i % 10) * 0.01, f64::from(i / 10) * 0.01, json!({ "v": 1 })))
        .collect();
    let index =
        GeoJsonIndex::new(&collection(features), &clustered(60.0, 14, vec![aggregate("n", ClusterOp::Sum, "v")]))
            .unwrap();
    for z in 0..=15u8 {
        let (x0, y0) = tile_of(z, 0.0, 0.1);
        let (x1, y1) = tile_of(z, 0.1, 0.0);
        let mut total = 0;
        let mut items = 0;
        for x in x0..=x1 {
            for y in y0..=y1 {
                let Some(bytes) = index.tile(z, x, y) else { continue };
                for f in decode(&bytes) {
                    let [px, py] = f.3.points()[0];
                    if !(0..EXTENT as i32).contains(&px) || !(0..EXTENT as i32).contains(&py) {
                        continue; // in the buffer: counted in its own tile
                    }
                    items += 1;
                    let count = f.2.iter().find(|(k, _)| k == "point_count").map(|(_, v)| v.clone());
                    total += count
                        .map_or(1, |c| c.trim_start_matches("UInt(").trim_end_matches(')').parse::<u32>().unwrap());
                    let n = f.2.iter().find(|(k, _)| k == "n").map(|(_, v)| v.clone());
                    if let (Some(n), Some(c)) = (n, f.2.iter().find(|(k, _)| k == "point_count")) {
                        assert_eq!(n.replace("Double(", "UInt(").replace(".0", ""), c.1, "the sum of v is the count");
                    }
                }
            }
        }
        assert_eq!(total, 100, "zoom {z}: every point counted once");
        if z <= 4 {
            assert_eq!(items, 1, "zoom {z}: one cluster");
        }
        if z == 15 {
            assert_eq!(items, 100, "past the clustering's maximum zoom");
        }
    }
}

#[test]
fn bad_data() {
    let err = GeoJsonIndex::from_slice(b"{ nope", &GeoJsonOptions::default()).unwrap_err();
    assert!(matches!(err, GeoJsonError::Json(_)), "{err}");
    let err = GeoJsonIndex::from_slice(b"[]", &GeoJsonOptions::default()).unwrap_err();
    assert!(matches!(err, GeoJsonError::NotGeoJson(_)));
    // A byte order mark is fine.
    let index =
        GeoJsonIndex::from_slice(b"\xEF\xBB\xBF{\"type\":\"Point\",\"coordinates\":[1,2]}", &GeoJsonOptions::default());
    assert_eq!(index.unwrap().feature_count(), 1);
    // Out-of-range options are brought into range.
    let options = GeoJsonOptions { max_zoom: 99, tolerance: f64::NAN, buffer: 1e9, ..clustered(-5.0, 200, Vec::new()) };
    let index = GeoJsonIndex::new(&json!({ "type": "Point", "coordinates": [0, 0] }), &options).unwrap();
    assert_eq!(index.max_zoom(), MAX_ZOOM);
    assert_eq!((index.options().tolerance, index.options().buffer), (0.0, MAX_BUFFER));
    assert_eq!(index.options().cluster.as_ref().map(|c| (c.radius, c.max_zoom)), Some((0.0, MAX_ZOOM)));
    assert!(index.tile(MAX_ZOOM, 1 << 23, 1 << 23).is_some());
    // An empty source has no tiles.
    let empty = GeoJsonIndex::new(&collection(Vec::new()), &clustered(50.0, 10, Vec::new())).unwrap();
    assert!(empty.tile(0, 0, 0).is_none());
}

#[test]
fn options_from_a_style() {
    let style = level_style::Style::from_jsonc(
        r#"{ "version": 1, "sources": { "s": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [] },
             "cluster": true, "cluster_radius": 30, "max_zoom": 12, "tolerance": 1, "buffer": 64, "promote_id": "code",
             "cluster_properties": { "total": { "op": "sum", "value": "count" } } } }, "layers": [] }"#,
    )
    .unwrap();
    let Some(level_style::Source::GeoJson(source)) = style.source("s") else { panic!() };
    let options = GeoJsonOptions::from_source(source);
    assert_eq!((options.max_zoom, options.tolerance, options.buffer), (12, 1.0, 64.0));
    assert_eq!(options.promote_id.as_deref(), Some("code"));
    let cluster = options.cluster.unwrap();
    assert_eq!((cluster.radius, cluster.max_zoom), (30.0, 11));
    assert_eq!(cluster.aggregates[0].name, "total");
    assert_eq!(cluster.aggregates[0].op, ClusterOp::Sum);
}

#[test]
fn indexes_are_shareable() {
    fn check<T: Send + Sync>() {}
    check::<GeoJsonIndex>();
    let _: MvtValue<'_> = MvtValue::Bool(true);
}
