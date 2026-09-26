//! The encoder round-trips through the decoder: random layers, features, properties and geometry come back as a model
//! of the encoder's rules predicts (repeated points written once, degenerate lines and rings skipped, rings wound for
//! their role, holes before any exterior ring dropped by the decoder).

use level_mvt::{GeomType, Geometry, LayerWriter, Tile, TileWriter, Value};
use proptest::prelude::*;

#[derive(Debug, Clone)]
enum OwnedValue {
    String(String),
    Float(f32),
    Double(f64),
    Int(i64),
    UInt(u64),
    SInt(i64),
    Bool(bool),
}

impl OwnedValue {
    fn as_value(&self) -> Value<'_> {
        match self {
            OwnedValue::String(s) => Value::String(s),
            OwnedValue::Float(v) => Value::Float(*v),
            OwnedValue::Double(v) => Value::Double(*v),
            OwnedValue::Int(v) => Value::Int(*v),
            OwnedValue::UInt(v) => Value::UInt(*v),
            OwnedValue::SInt(v) => Value::SInt(*v),
            OwnedValue::Bool(v) => Value::Bool(*v),
        }
    }
}

#[derive(Debug, Clone)]
enum Geom {
    Points(Vec<[i32; 2]>),
    Lines(Vec<Vec<[i32; 2]>>),
    /// Rings, each with whether it's an exterior ring.
    Polygons(Vec<(Vec<[i32; 2]>, bool)>),
}

#[derive(Debug, Clone)]
struct FeatureSpec {
    id: Option<u64>,
    properties: Vec<(String, OwnedValue)>,
    geometry: Geom,
}

#[derive(Debug, Clone)]
struct LayerSpec {
    extent: u32,
    features: Vec<FeatureSpec>,
}

fn value() -> impl Strategy<Value = OwnedValue> {
    prop_oneof![
        prop_oneof![Just(String::new()), "[a-c]{1,3}", "\\PC{0,8}"].prop_map(OwnedValue::String),
        (-1e6f32..1e6).prop_map(OwnedValue::Float),
        any::<f64>().prop_filter("finite", |v| v.is_finite()).prop_map(OwnedValue::Double),
        any::<i64>().prop_map(OwnedValue::Int),
        prop_oneof![0..4u64, any::<u64>()].prop_map(OwnedValue::UInt),
        any::<i64>().prop_map(OwnedValue::SInt),
        any::<bool>().prop_map(OwnedValue::Bool),
    ]
}

/// Points on a small grid (so repeats and degenerate shapes are common), or anywhere within ±2^20.
fn point() -> impl Strategy<Value = [i32; 2]> {
    prop_oneof![
        3 => (-4..4i32, -4..4i32).prop_map(|(x, y)| [x * 16, y * 16]),
        1 => (-(1 << 20)..(1 << 20), -(1 << 20)..(1 << 20)).prop_map(|(x, y)| [x, y]),
    ]
}

fn geometry() -> impl Strategy<Value = Geom> {
    let path = || prop::collection::vec(point(), 0..8);
    prop_oneof![
        prop::collection::vec(point(), 0..6).prop_map(Geom::Points),
        prop::collection::vec(path(), 0..4).prop_map(Geom::Lines),
        prop::collection::vec((path(), any::<bool>()), 0..5).prop_map(Geom::Polygons),
    ]
}

fn feature() -> impl Strategy<Value = FeatureSpec> {
    let key = prop_oneof![Just("class".to_string()), Just(String::new()), "[a-e]{1,2}"];
    (proptest::option::of(any::<u64>()), prop::collection::vec((key, value()), 0..5), geometry())
        .prop_map(|(id, properties, geometry)| FeatureSpec { id, properties, geometry })
}

fn layer() -> impl Strategy<Value = LayerSpec> {
    (1..=8192u32, prop::collection::vec(feature(), 0..6)).prop_map(|(extent, features)| LayerSpec { extent, features })
}

fn dedup(points: &[[i32; 2]]) -> Vec<[i32; 2]> {
    let mut out: Vec<[i32; 2]> = Vec::new();
    for &p in points {
        if out.last() != Some(&p) {
            out.push(p);
        }
    }
    out
}

fn area(ring: &[[i32; 2]]) -> i128 {
    (0..ring.len())
        .map(|i| {
            let ([x0, y0], [x1, y1]) = (ring[i], ring[(i + 1) % ring.len()]);
            i128::from(x0) * i128::from(y1) - i128::from(x1) * i128::from(y0)
        })
        .sum()
}

/// The polygons the decoder should find: each as its exterior ring and holes.
type Polygons = Vec<(Vec<[i32; 2]>, Vec<Vec<[i32; 2]>>)>;

fn expected_polygons(rings: &[(Vec<[i32; 2]>, bool)]) -> Polygons {
    let mut polygons: Polygons = Vec::new();
    for (ring, exterior) in rings {
        let mut ring = dedup(ring);
        if ring.len() > 1 && ring.first() == ring.last() {
            ring.pop();
        }
        let a = area(&ring);
        if ring.len() < 3 || a == 0 {
            continue;
        }
        if (a > 0) != *exterior {
            ring[1..].reverse();
        }
        if *exterior {
            polygons.push((ring, Vec::new()));
        } else if let Some(polygon) = polygons.last_mut() {
            polygon.1.push(ring);
        }
    }
    polygons
}

fn kind(geometry: &Geom) -> GeomType {
    match geometry {
        Geom::Points(_) => GeomType::Point,
        Geom::Lines(_) => GeomType::LineString,
        Geom::Polygons(_) => GeomType::Polygon,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn round_trips(layers in prop::collection::vec(layer(), 0..4)) {
        let mut tile = TileWriter::new();
        for (i, spec) in layers.iter().enumerate() {
            let mut layer = LayerWriter::new(&format!("layer{i}")).with_extent(spec.extent);
            for f in &spec.features {
                let mut writer = layer.feature(kind(&f.geometry));
                if let Some(id) = f.id {
                    writer.set_id(id);
                }
                for (key, value) in &f.properties {
                    writer.property(key, value.as_value());
                }
                match &f.geometry {
                    Geom::Points(points) => writer.points(points),
                    Geom::Lines(lines) => {
                        for line in lines {
                            writer.line(line);
                        }
                    }
                    Geom::Polygons(rings) => {
                        for (ring, exterior) in rings {
                            writer.ring(ring, *exterior);
                        }
                    }
                }
                writer.finish();
            }
            prop_assert_eq!(layer.feature_count(), spec.features.len());
            tile.push_layer(&layer);
        }
        let bytes = tile.finish();

        let tile = Tile::parse(&bytes).unwrap();
        prop_assert_eq!(tile.len(), layers.len());
        let mut geometry = Geometry::new();
        for ((i, spec), decoded) in layers.iter().enumerate().zip(tile.layers()) {
            let decoded = decoded.unwrap();
            prop_assert_eq!(decoded.name(), format!("layer{i}"));
            prop_assert_eq!(decoded.extent(), spec.extent);
            prop_assert_eq!(decoded.version(), 2);
            prop_assert_eq!(decoded.feature_count(), spec.features.len());
            // The tables hold each key and value once.
            let mut keys = decoded.keys().to_vec();
            keys.sort_unstable();
            keys.dedup();
            prop_assert_eq!(keys.len(), decoded.keys().len());
            for (f, feature) in spec.features.iter().zip(decoded.features()) {
                let feature = feature.unwrap();
                prop_assert_eq!(feature.id(), f.id);
                prop_assert_eq!(feature.geom_type(), kind(&f.geometry));
                let properties: Vec<(&str, Value<'_>)> = feature.properties().collect();
                let expected: Vec<(&str, Value<'_>)> =
                    f.properties.iter().map(|(k, v)| (k.as_str(), v.as_value())).collect();
                prop_assert_eq!(properties, expected);
                feature.geometry(&mut geometry).unwrap();
                match &f.geometry {
                    Geom::Points(points) => prop_assert_eq!(geometry.points(), &points[..]),
                    Geom::Lines(lines) => {
                        let expected: Vec<Vec<[i32; 2]>> =
                            lines.iter().map(|l| dedup(l)).filter(|l| l.len() >= 2).collect();
                        let got: Vec<Vec<[i32; 2]>> = geometry.lines().map(<[_]>::to_vec).collect();
                        prop_assert_eq!(got, expected);
                    }
                    Geom::Polygons(rings) => {
                        let got: Polygons = geometry
                            .polygons()
                            .map(|p| (p.exterior().to_vec(), p.holes().map(<[_]>::to_vec).collect()))
                            .collect();
                        prop_assert_eq!(got, expected_polygons(rings));
                    }
                }
            }
        }
    }
}
