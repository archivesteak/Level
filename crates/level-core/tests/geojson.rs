//! GeoJSON tiling and clustering through the public API: robustness against random and corrupt input, the tiling
//! invariants (geometry stays within the tile and its buffer, every point is in exactly one tile of a zoom, clusters
//! account for every point), and GeoJSON tiles building buckets like any vector tile.

use std::collections::HashMap;
use std::sync::Arc;

use level_core::bucket::{BuildSpec, Builder};
use level_core::geojson::{ClusterAggregate, ClusterOptions, EXTENT, GeoJsonIndex, GeoJsonOptions};
use level_core::symbol::SymbolResources;
use level_mvt::{GeomType, Geometry, Tile, Value as MvtValue};
use level_style::{ClusterOp, Expression, Style, Type};
use proptest::prelude::*;
use serde_json::{Value, json};

/// A decoded feature: id, type, geometry and properties.
struct Decoded {
    id: Option<u64>,
    kind: GeomType,
    geometry: Geometry,
    properties: HashMap<String, String>,
}

impl Decoded {
    fn number(&self, key: &str) -> Option<u64> {
        self.properties.get(key)?.parse().ok()
    }
}

fn decode(bytes: &[u8]) -> Vec<Decoded> {
    let tile = Tile::parse(bytes).expect("tiles are valid MVT");
    assert_eq!(tile.len(), 1);
    let layer = tile.layer("").unwrap().expect("the layer is named \"\"");
    assert_eq!(layer.extent(), EXTENT);
    layer
        .features()
        .map(|feature| {
            let feature = feature.expect("valid features");
            let mut geometry = Geometry::new();
            feature.geometry(&mut geometry).expect("valid geometry");
            let properties = feature
                .properties()
                .map(|(k, v)| {
                    let v = match v {
                        MvtValue::String(s) => s.to_owned(),
                        MvtValue::UInt(n) => n.to_string(),
                        MvtValue::Bool(b) => b.to_string(),
                        other => format!("{:?}", other.as_f64()),
                    };
                    (k.to_owned(), v)
                })
                .collect();
            Decoded { id: feature.id(), kind: feature.geom_type(), geometry, properties }
        })
        .collect()
}

/// Every tile of zoom `z` (for small zooms).
fn all_tiles(z: u8) -> impl Iterator<Item = (u32, u32)> {
    let n = 1u32 << z;
    (0..n).flat_map(move |x| (0..n).map(move |y| (x, y)))
}

/// The tile of zoom `z` holding `[lng, lat]`, and the tiles around it (wrapping around the antimeridian).
fn tiles_around(z: u8, [lng, lat]: [f64; 2], out: &mut Vec<(u32, u32)>) {
    let p = level_geo::MercatorPoint::from_lng_lat(level_geo::LngLat::new(lng, lat)).wrapped();
    let n = 1i64 << z;
    let (x, y) = ((p.x * n as f64) as i64, (p.y * n as f64) as i64);
    for dx in -1..=1 {
        for dy in -1..=1 {
            if (0..n).contains(&(y + dy)) {
                out.push(((x + dx).rem_euclid(n) as u32, (y + dy) as u32));
            }
        }
    }
}

fn inside(p: [i32; 2]) -> bool {
    p.iter().all(|v| (0..EXTENT as i32).contains(v))
}

/// A GeoJSON-like value: objects with GeoJSON's keys and random values, nested.
fn geojsonish() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        any::<f64>().prop_filter("JSON has no NaN", |v| v.is_finite()).prop_map(Value::from),
        (-200.0..200.0f64).prop_map(Value::from),
        prop_oneof![
            Just("FeatureCollection"),
            Just("Feature"),
            Just("Point"),
            Just("MultiPoint"),
            Just("LineString"),
            Just("MultiLineString"),
            Just("Polygon"),
            Just("MultiPolygon"),
            Just("GeometryCollection"),
            Just("nonsense"),
        ]
        .prop_map(Value::from),
    ];
    leaf.prop_recursive(6, 200, 6, |inner| {
        let key = prop_oneof![
            Just("type"),
            Just("features"),
            Just("geometry"),
            Just("geometries"),
            Just("coordinates"),
            Just("properties"),
            Just("id"),
            Just("code"),
        ];
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
            prop::collection::vec((key, inner), 0..6)
                .prop_map(|entries| Value::Object(entries.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())),
        ]
    })
}

fn position() -> impl Strategy<Value = [f64; 2]> {
    prop_oneof![
        4 => (-180.0..180.0f64, -80.0..80.0f64).prop_map(|(lng, lat)| [lng, lat]),
        // On tile borders exactly, and near the antimeridian.
        1 => (0..512i32, -60..60i32).prop_map(|(i, j)| [-180.0 + f64::from(i) * 360.0 / 512.0, f64::from(j)]),
        1 => (179.0..181.0f64, -10.0..10.0f64).prop_map(|(lng, lat)| [lng, lat]),
    ]
}

fn options(buffer: f64, cluster: bool) -> GeoJsonOptions {
    let aggregates = vec![ClusterAggregate {
        name: "total".into(),
        op: ClusterOp::Sum,
        value: Expression::compile("weight", Type::Number).unwrap(),
    }];
    GeoJsonOptions {
        buffer,
        cluster: cluster.then_some(ClusterOptions { radius: 60.0, max_zoom: 4, aggregates }),
        ..GeoJsonOptions::default()
    }
}

fn points_collection(points: &[[f64; 2]]) -> Value {
    let features: Vec<Value> = points
        .iter()
        .enumerate()
        .map(|(i, p)| {
            json!({ "type": "Feature", "id": i, "properties": { "weight": 2 },
                    "geometry": { "type": "Point", "coordinates": p } })
        })
        .collect();
    json!({ "type": "FeatureCollection", "features": features })
}

/// Cuts a few tiles of every kind, checking they decode.
fn exercise(index: &GeoJsonIndex) {
    for z in 0..=2 {
        for (x, y) in all_tiles(z) {
            if let Some(bytes) = index.tile(z, x, y) {
                decode(&bytes);
            }
        }
    }
    for (z, x, y) in [(10, 511, 511), (18, 131_072, 131_072), (24, 0, 0), (25, 0, 0), (255, u32::MAX, u32::MAX)] {
        if let Some(bytes) = index.tile(z, x, y) {
            decode(&bytes);
        }
    }
    for id in [0, 1, 7, u64::MAX] {
        let _ = (index.expansion_zoom(id), index.children(id), index.leaves(id, 5, 1));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn random_geojson_never_panics(value in geojsonish(), cluster in any::<bool>()) {
        let options = GeoJsonOptions { promote_id: Some("code".into()), ..options(128.0, cluster) };
        if let Ok(index) = GeoJsonIndex::new(&value, &options) {
            exercise(&index);
        }
        let text = value.to_string();
        let _ = GeoJsonIndex::from_slice(text.as_bytes(), &options);
    }

    #[test]
    fn corrupt_bytes_never_panic(bytes in prop::collection::vec(any::<u8>(), 0..300), cut in any::<prop::sample::Index>(),
                                 flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 0..8)) {
        let _ = GeoJsonIndex::from_slice(&bytes, &GeoJsonOptions::default());
        // A valid document, truncated and with bytes changed.
        let mut text = json!({ "type": "FeatureCollection", "features": [
            { "type": "Feature", "id": "x", "properties": { "a": [1, { "b": null }] },
              "geometry": { "type": "Polygon", "coordinates": [[[0, 0], [10, 0], [10, 10], [0, 0]]] } },
            { "type": "Feature", "geometry": { "type": "MultiLineString", "coordinates": [[[-170, 5], [170, 5]]] } },
        ] }).to_string().into_bytes();
        for (at, byte) in flips {
            let i = at.index(text.len());
            text[i] = byte;
        }
        text.truncate(cut.index(text.len() + 1));
        if let Ok(index) = GeoJsonIndex::from_slice(&text, &options(64.0, true)) {
            exercise(&index);
        }
    }

    #[test]
    fn geometry_stays_within_the_tile_and_its_buffer(
        lines in prop::collection::vec(prop::collection::vec(position(), 2..12), 1..6),
        rings in prop::collection::vec(prop::collection::vec(position(), 3..10), 0..4),
        buffer in 0.0..=512.0f64,
        tolerance in 0.0..2.0f64,
    ) {
        let mut features: Vec<Value> = lines
            .iter()
            .map(|l| json!({ "type": "Feature", "geometry": { "type": "LineString", "coordinates": l } }))
            .collect();
        features.extend(rings.iter().map(|r| {
            json!({ "type": "Feature", "geometry": { "type": "Polygon", "coordinates": [r] } })
        }));
        let data = json!({ "type": "FeatureCollection", "features": features });
        let options = GeoJsonOptions { buffer, tolerance, max_zoom: 8, ..GeoJsonOptions::default() };
        let index = GeoJsonIndex::new(&data, &options).unwrap();
        prop_assert_eq!(index.skipped(), 0);
        // The buffer in tile units, and half a unit of rounding.
        let limit = (buffer * f64::from(EXTENT) / 512.0).round() as i32;
        let mut tiles = Vec::new();
        for z in [0u8, 1, 3, 8] {
            tiles.clear();
            for p in lines.iter().chain(&rings).flatten() {
                tiles_around(z, *p, &mut tiles);
            }
            tiles.sort_unstable();
            tiles.dedup();
            for &(x, y) in &tiles {
                let Some(bytes) = index.tile(z, x, y) else { continue };
                for feature in decode(&bytes) {
                    for &[px, py] in feature.geometry.points() {
                        prop_assert!(
                            (-limit..=EXTENT as i32 + limit).contains(&px) && (-limit..=EXTENT as i32 + limit).contains(&py),
                            "{z}/{x}/{y}: ({px}, {py}) beyond the buffer {limit}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn every_point_is_in_exactly_one_tile_of_a_zoom(points in prop::collection::vec(position(), 1..120),
                                                    buffer in 0.0..=512.0f64) {
        let index = GeoJsonIndex::new(&points_collection(&points), &options(buffer, false)).unwrap();
        let mut tiles = Vec::new();
        for z in [0u8, 1, 2, 5, 9, 18] {
            tiles.clear();
            for p in &points {
                tiles_around(z, *p, &mut tiles);
            }
            tiles.sort_unstable();
            tiles.dedup();
            let mut seen = vec![0u32; points.len()];
            for &(x, y) in &tiles {
                let Some(bytes) = index.tile(z, x, y) else { continue };
                for feature in decode(&bytes) {
                    prop_assert_eq!(feature.kind, GeomType::Point);
                    let id = feature.id.unwrap() as usize;
                    seen[id] += feature.geometry.points().iter().filter(|&&p| inside(p)).count() as u32;
                }
            }
            prop_assert!(seen.iter().all(|&n| n == 1), "z{}: {:?}", z, seen);
        }
    }

    #[test]
    fn clusters_account_for_every_point(points in prop::collection::vec(position(), 1..150)) {
        let index = GeoJsonIndex::new(&points_collection(&points), &options(128.0, true)).unwrap();
        let mut cluster_ids = Vec::new();
        for z in 0..=5u8 {
            let (mut total, mut sum) = (0u64, 0u64);
            for (x, y) in all_tiles(z) {
                let Some(bytes) = index.tile(z, x, y) else { continue };
                for feature in decode(&bytes) {
                    // A point and its world copy in the buffer are one feature: count what's in the tile.
                    let shown = feature.geometry.points().iter().filter(|&&p| inside(p)).count() as u64;
                    prop_assert!(shown <= 1);
                    if shown == 0 {
                        continue;
                    }
                    let count = feature.number("point_count").unwrap_or(1);
                    total += count;
                    // Each point weighs 2.
                    let weight = feature.properties.get("total").map_or(2, |t| {
                        t.trim_start_matches("Some(").trim_end_matches(')').parse::<f64>().unwrap() as u64
                    });
                    sum += weight;
                    prop_assert_eq!(weight, 2 * count);
                    if let Some(id) = feature.number("cluster_id") {
                        prop_assert!(count >= 2);
                        prop_assert_eq!(feature.id, None);
                        cluster_ids.push((z, id, count));
                    } else {
                        prop_assert!(feature.id.is_some());
                    }
                }
            }
            prop_assert_eq!(total, points.len() as u64, "zoom {}", z);
            prop_assert_eq!(sum, 2 * points.len() as u64, "zoom {}", z);
        }
        // Every cluster shown comes apart at its expansion zoom, into what it counts.
        for (z, id, count) in cluster_ids {
            let expansion = index.expansion_zoom(id).unwrap();
            prop_assert!(expansion > z && expansion <= 5);
            let children = index.children(id).unwrap();
            prop_assert!(children.len() >= 2);
            let children_count: u64 =
                children.iter().map(|c| c.properties.get("point_count").and_then(Value::as_u64).unwrap_or(1)).sum();
            prop_assert_eq!(children_count, count);
            prop_assert_eq!(index.leaves(id, usize::MAX, 0).unwrap().len() as u64, count);
        }
    }
}

#[test]
fn geojson_tiles_build_like_vector_tiles() {
    let style = Style::from_jsonc(
        r##"{
          "version": 1,
          "sources": { "places": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } } },
          "layers": [
            { "id": "areas", "type": "fill", "source": "places", "color": "#88aa88" },
            { "id": "paths", "type": "line", "source": "places", "color": "#333333", "width": 2 },
            { "id": "names", "type": "symbol", "source": "places", "text": "name", "text_size": 12 }
          ]
        }"##,
    )
    .unwrap();
    let data = json!({ "type": "FeatureCollection", "features": [
        { "type": "Feature", "properties": { "name": "Park" },
          "geometry": { "type": "Polygon", "coordinates": [[[-122.69, 45.51], [-122.67, 45.51], [-122.67, 45.53], [-122.69, 45.53], [-122.69, 45.51]]] } },
        { "type": "Feature", "properties": { "name": "Trail" },
          "geometry": { "type": "LineString", "coordinates": [[-122.70, 45.50], [-122.66, 45.54]] } },
        { "type": "Feature", "properties": { "name": "Pioneer Square" },
          "geometry": { "type": "Point", "coordinates": [-122.679, 45.519] } },
    ] });
    let index = GeoJsonIndex::new(&data, &GeoJsonOptions::default()).unwrap();
    let mut spec = BuildSpec::for_source(&style, "places", Arc::new(style.palette(None)));
    spec.symbols = Some(Arc::new(SymbolResources::new(Arc::new(level_text::FontLibrary::with_builtin_fonts()))));
    let mut tiles = Vec::new();
    tiles_around(13, [-122.679, 45.519], &mut tiles);
    let mut builder = Builder::new();
    let (mut fills, mut lines, mut labels) = (0, 0, 0);
    for (x, y) in tiles {
        let Some(bytes) = index.tile(13, x, y) else { continue };
        let buckets = builder.build_at(&spec, &bytes, 13, 13.0).unwrap();
        assert_eq!(buckets.skipped_features, 0);
        fills += buckets.fill.indices.len();
        lines += buckets.line.indices.len();
        labels += buckets.symbols.symbols.len();
    }
    assert!(fills > 0 && lines > 0, "fills {fills}, lines {lines}");
    // The park and the square get point labels where their anchors are in a tile; the trail a point label too.
    assert!(labels >= 2, "{labels} labels");
}
