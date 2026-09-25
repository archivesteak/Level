//! Decodes every real OpenMapTiles fixture and checks the result against an independent reference decoder.

mod common;

use level_mvt::{GeomType, Geometry, Tile, Value};

/// A deliberately naive MVT decoder: allocating, recursive and written straight from the specification. It assumes
/// valid input and panics otherwise.
mod reference {
    use level_mvt::Value;

    pub enum Field<'a> {
        Varint(u64),
        Bytes(&'a [u8]),
        Fixed32([u8; 4]),
        Fixed64([u8; 8]),
    }

    fn varint(buf: &[u8], pos: &mut usize) -> u64 {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = buf[*pos];
            *pos += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return value;
            }
        }
        panic!("overlong varint");
    }

    /// Splits a message into `(field number, value)` pairs.
    pub fn fields(buf: &[u8]) -> Vec<(u64, Field<'_>)> {
        let mut out = Vec::new();
        let mut pos = 0;
        while pos < buf.len() {
            let tag = varint(buf, &mut pos);
            let field = match tag & 7 {
                0 => Field::Varint(varint(buf, &mut pos)),
                1 => {
                    pos += 8;
                    Field::Fixed64(buf[pos - 8..pos].try_into().unwrap())
                }
                2 => {
                    let len = varint(buf, &mut pos) as usize;
                    pos += len;
                    Field::Bytes(&buf[pos - len..pos])
                }
                5 => {
                    pos += 4;
                    Field::Fixed32(buf[pos - 4..pos].try_into().unwrap())
                }
                wire => panic!("unexpected wire type {wire}"),
            };
            out.push((tag >> 3, field));
        }
        out
    }

    fn packed(buf: &[u8]) -> Vec<u32> {
        let mut out = Vec::new();
        let mut pos = 0;
        while pos < buf.len() {
            out.push(varint(buf, &mut pos) as u32);
        }
        out
    }

    pub struct Layer<'a> {
        pub name: &'a str,
        pub version: u64,
        pub extent: u64,
        pub keys: Vec<&'a str>,
        pub values: Vec<Value<'a>>,
        pub features: Vec<Feature>,
    }

    pub struct Feature {
        pub id: Option<u64>,
        pub geom_type: u64,
        pub tags: Vec<u32>,
        pub geometry: Vec<u32>,
    }

    pub fn tile(buf: &[u8]) -> Vec<Layer<'_>> {
        fields(buf)
            .into_iter()
            .filter_map(|(n, f)| match (n, f) {
                (3, Field::Bytes(b)) => Some(layer(b)),
                _ => None,
            })
            .collect()
    }

    fn layer(buf: &[u8]) -> Layer<'_> {
        let mut layer = Layer { name: "", version: 1, extent: 4096, keys: vec![], values: vec![], features: vec![] };
        for (n, f) in fields(buf) {
            match (n, f) {
                (1, Field::Bytes(b)) => layer.name = std::str::from_utf8(b).unwrap(),
                (2, Field::Bytes(b)) => layer.features.push(feature(b)),
                (3, Field::Bytes(b)) => layer.keys.push(std::str::from_utf8(b).unwrap()),
                (4, Field::Bytes(b)) => layer.values.push(value(b)),
                (5, Field::Varint(v)) => layer.extent = v,
                (15, Field::Varint(v)) => layer.version = v,
                _ => panic!("unexpected layer field {n}"),
            }
        }
        layer
    }

    fn feature(buf: &[u8]) -> Feature {
        let mut feature = Feature { id: None, geom_type: 0, tags: vec![], geometry: vec![] };
        for (n, f) in fields(buf) {
            match (n, f) {
                (1, Field::Varint(v)) => feature.id = Some(v),
                (2, Field::Bytes(b)) => feature.tags = packed(b),
                (3, Field::Varint(v)) => feature.geom_type = v,
                (4, Field::Bytes(b)) => feature.geometry = packed(b),
                _ => panic!("unexpected feature field {n}"),
            }
        }
        feature
    }

    fn value(buf: &[u8]) -> Value<'_> {
        let mut out = fields(buf);
        assert_eq!(out.len(), 1, "a value sets exactly one field");
        match out.pop().unwrap() {
            (1, Field::Bytes(b)) => Value::String(std::str::from_utf8(b).unwrap()),
            (2, Field::Fixed32(b)) => Value::Float(f32::from_le_bytes(b)),
            (3, Field::Fixed64(b)) => Value::Double(f64::from_le_bytes(b)),
            (4, Field::Varint(v)) => Value::Int(v as i64),
            (5, Field::Varint(v)) => Value::UInt(v),
            (6, Field::Varint(v)) => Value::SInt(((v >> 1) as i64) ^ -((v & 1) as i64)),
            (7, Field::Varint(v)) => Value::Bool(v != 0),
            (n, _) => panic!("unexpected value field {n}"),
        }
    }

    /// Decodes a command stream into paths: one per MoveTo, with the points that follow it.
    pub fn paths(geometry: &[u32]) -> Vec<Vec<[i32; 2]>> {
        let mut paths: Vec<Vec<[i32; 2]>> = Vec::new();
        let (mut x, mut y) = (0i32, 0i32);
        let mut i = 0;
        while i < geometry.len() {
            let (id, count) = (geometry[i] & 7, geometry[i] >> 3);
            i += 1;
            match id {
                1 | 2 => {
                    for _ in 0..count {
                        let zz = |v: u32| ((v >> 1) as i32) ^ -((v & 1) as i32);
                        x += zz(geometry[i]);
                        y += zz(geometry[i + 1]);
                        i += 2;
                        if id == 1 {
                            paths.push(Vec::new());
                        }
                        paths.last_mut().unwrap().push([x, y]);
                    }
                }
                7 => assert_eq!(count, 1),
                _ => panic!("unknown command {id}"),
            }
        }
        paths
    }

    /// Twice the signed area of a ring, exactly.
    pub fn area(ring: &[[i32; 2]]) -> i128 {
        let mut sum = 0i128;
        for i in 0..ring.len() {
            let (p, q) = (ring[i], ring[(i + 1) % ring.len()]);
            sum += i128::from(p[0]) * i128::from(q[1]) - i128::from(q[0]) * i128::from(p[1]);
        }
        sum
    }

    /// Groups rings into polygons the MVT way.
    pub fn polygons(geometry: &[u32]) -> Vec<Vec<Vec<[i32; 2]>>> {
        let mut polygons: Vec<Vec<Vec<[i32; 2]>>> = Vec::new();
        for mut ring in paths(geometry) {
            if ring.len() > 1 && ring.first() == ring.last() {
                ring.pop();
            }
            let area = area(&ring);
            if area > 0 {
                polygons.push(vec![ring]);
            } else if area < 0
                && let Some(polygon) = polygons.last_mut()
            {
                polygon.push(ring);
            }
        }
        polygons
    }
}

const OPENMAPTILES_LAYERS: [&str; 16] = [
    "aerodrome_label",
    "aeroway",
    "boundary",
    "building",
    "housenumber",
    "landcover",
    "landuse",
    "mountain_peak",
    "park",
    "place",
    "poi",
    "transportation",
    "transportation_name",
    "water",
    "water_name",
    "waterway",
];

#[test]
fn every_fixture_matches_the_reference() {
    let mut geometry = Geometry::new();
    let (mut features, mut polygons, mut rings, mut lines, mut points) = (0, 0, 0, 0, 0);
    for (id, bytes) in common::fixtures() {
        let tile = Tile::parse(&bytes).unwrap_or_else(|e| panic!("{id}: {e}"));
        let expected = reference::tile(&bytes);
        assert_eq!(tile.layer_names().collect::<Vec<_>>(), expected.iter().map(|l| l.name).collect::<Vec<_>>());

        for (layer, expected) in tile.layers().zip(&expected) {
            let layer = layer.unwrap_or_else(|e| panic!("{id}: {e}"));
            let context = format!("{id} {}", layer.name());
            assert!(OPENMAPTILES_LAYERS.contains(&layer.name()), "{context}: not an OpenMapTiles layer");
            assert_eq!(layer.extent(), 4096, "{context}");
            assert_eq!(u64::from(layer.extent()), expected.extent, "{context}");
            assert_eq!(layer.version(), 2, "{context}");
            assert_eq!(u64::from(layer.version()), expected.version, "{context}");
            assert_eq!(layer.keys(), expected.keys.as_slice(), "{context}");
            assert_eq!(layer.value_count(), expected.values.len(), "{context}");
            for (i, value) in expected.values.iter().enumerate() {
                assert_eq!(layer.value(i as u32).as_ref(), Some(value), "{context} value {i}");
            }
            assert_eq!(layer.feature_count(), expected.features.len(), "{context}");
            assert_eq!(layer.features().len(), expected.features.len(), "{context}");

            for (feature, expected) in layer.features().zip(&expected.features) {
                let feature = feature.unwrap_or_else(|e| panic!("{context}: {e}"));
                features += 1;
                assert_eq!(feature.id(), expected.id, "{context}");
                assert_eq!(feature.geom_type() as u64, expected.geom_type, "{context}");

                let props: Vec<_> = feature.properties().collect();
                let expected_props: Vec<_> = expected
                    .tags
                    .chunks(2)
                    .map(|kv| (layer.keys()[kv[0] as usize], layer.value(kv[1]).unwrap()))
                    .collect();
                assert_eq!(props, expected_props, "{context}");
                for (key, value) in &props {
                    let key_idx = layer.key_index(key).unwrap();
                    assert_eq!(feature.property_by_index(key_idx).as_ref(), Some(value), "{context} {key}");
                    assert_eq!(feature.property(key).as_ref(), Some(value), "{context} {key}");
                }

                feature.geometry(&mut geometry).unwrap_or_else(|e| panic!("{context}: {e}"));
                assert_eq!(geometry.kind(), feature.geom_type());
                match feature.geom_type() {
                    GeomType::Point => {
                        let expected: Vec<_> = reference::paths(&expected.geometry).concat();
                        assert_eq!(geometry.points(), expected.as_slice(), "{context}");
                        points += expected.len();
                    }
                    GeomType::LineString => {
                        let expected: Vec<_> =
                            reference::paths(&expected.geometry).into_iter().filter(|l| l.len() >= 2).collect();
                        assert_eq!(geometry.lines().collect::<Vec<_>>(), expected, "{context}");
                        lines += expected.len();
                    }
                    GeomType::Polygon => {
                        let expected = reference::polygons(&expected.geometry);
                        let actual: Vec<Vec<&[[i32; 2]]>> = geometry.polygons().map(|p| p.rings().collect()).collect();
                        assert_eq!(actual, expected, "{context}");
                        for polygon in geometry.polygons() {
                            assert!(reference::area(polygon.exterior()) > 0, "{context}");
                            assert!(polygon.holes().all(|h| reference::area(h) < 0), "{context}");
                            assert_eq!(polygon.points(), polygon.rings().collect::<Vec<_>>().concat());
                            rings += polygon.ring_count();
                        }
                        polygons += expected.len();
                    }
                    GeomType::Unknown => assert!(geometry.is_empty()),
                }
            }
        }
    }
    // Make sure the comparison covered real data.
    assert!(features > 50_000, "{features} features");
    assert!(polygons > 10_000 && rings > polygons, "{polygons} polygons, {rings} rings");
    assert!(lines > 10_000 && points > 10_000, "{lines} lines, {points} points");
}

#[test]
fn densest_tile_inventory() {
    let bytes = common::tile(common::DENSEST);
    let tile = Tile::parse(&bytes).unwrap();
    let names: Vec<_> = tile.layer_names().collect();
    assert_eq!(
        names,
        [
            "aeroway",
            "boundary",
            "building",
            "housenumber",
            "landcover",
            "landuse",
            "mountain_peak",
            "park",
            "place",
            "poi",
            "transportation",
            "transportation_name",
            "water",
            "water_name",
        ]
    );
    let count = |name: &str| tile.layer(name).unwrap().unwrap().feature_count();
    assert_eq!(count("transportation"), 1073);
    assert_eq!(count("building"), 196);
    assert_eq!(count("poi"), 4163);
    assert_eq!(count("housenumber"), 1057);
}

#[test]
fn schema_properties() {
    for (id, bytes) in common::fixtures() {
        let tile = Tile::parse(&bytes).unwrap();
        // Every transportation and water feature has a string `class`.
        for name in ["transportation", "water", "landcover"] {
            let Some(layer) = tile.layer(name).unwrap() else { continue };
            let class = layer.key_index("class").unwrap_or_else(|| panic!("{id} {name}: no class key"));
            for feature in layer.features() {
                let feature = feature.unwrap();
                let value = feature.property_by_index(class).and_then(|v| v.as_str());
                assert!(value.is_some_and(|v| !v.is_empty()), "{id} {name}: feature without class");
                assert_eq!(feature.property("class").and_then(|v| v.as_str()), value);
            }
        }
        // Buildings: heights are numbers when present.
        if let Some(layer) = tile.layer("building").unwrap() {
            for feature in layer.features() {
                let feature = feature.unwrap();
                assert_eq!(feature.geom_type(), GeomType::Polygon);
                if let Some(height) = feature.property("render_height") {
                    assert!(height.as_f64().is_some_and(|h| h >= 0.0), "{id}: {height:?}");
                }
            }
        }
        // Named places have a string name.
        if let Some(layer) = tile.layer("place").unwrap() {
            for feature in layer.features() {
                let feature = feature.unwrap();
                assert_eq!(feature.geom_type(), GeomType::Point);
                assert!(feature.property("name").and_then(|v| v.as_str()).is_some(), "{id}: unnamed place");
            }
        }
        assert!(tile.layer("no-such-layer").unwrap().is_none());
    }
}

#[test]
fn values_outlive_the_layer() {
    let bytes = common::tile(common::DENSEST);
    let tile = Tile::parse(&bytes).unwrap();
    let names: Vec<&str> = {
        let layer = tile.layer("transportation_name").unwrap().unwrap();
        layer.features().filter_map(|f| f.ok()?.property("name")?.as_str()).collect()
    };
    assert!(names.len() > 100);
    assert!(names.iter().all(|n| !n.is_empty()));
    assert!(matches!(Value::from(names[0]), Value::String(_)));
}
