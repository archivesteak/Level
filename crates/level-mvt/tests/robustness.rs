//! Malformed input never panics: random bytes, truncated and corrupted real tiles, and random but well-framed tiles.

mod common;

use std::sync::OnceLock;
use std::time::Instant;

use level_mvt::{GeomType, Geometry, Tile};
use proptest::prelude::*;

/// Decodes everything reachable from `bytes` through every accessor, checking the invariants that must hold even
/// for garbage. Returns a count, so that nothing is optimised away.
fn decode_everything(bytes: &[u8]) -> usize {
    let Ok(tile) = Tile::parse(bytes) else { return 0 };
    let mut geometry = Geometry::new();
    let mut n = tile.len();
    for name in tile.layer_names() {
        n += usize::from(tile.layer(name).is_ok_and(|l| l.is_some()));
    }
    for layer in tile.layers() {
        let Ok(layer) = layer else { continue };
        assert!(layer.extent() > 0);
        n += layer.version() as usize;
        for key in layer.keys() {
            let idx = layer.key_index(key).unwrap();
            assert_eq!(layer.key(idx), Some(*key));
        }
        for idx in 0..=layer.value_count() as u32 {
            n += usize::from(layer.value(idx).is_some());
        }
        let mut features = layer.features();
        let mut count = 0;
        while let Some(feature) = {
            assert_eq!(features.len(), layer.feature_count() - count);
            features.next()
        } {
            count += 1;
            let Ok(feature) = feature else { continue };
            n += feature.id().map_or(0, |id| id as usize & 1);
            n += feature.properties().count();
            for idx in 0..=layer.keys().len() as u32 {
                n += usize::from(feature.property_by_index(idx).is_some());
            }
            n += usize::from(feature.property("name").is_some());
            match feature.geometry(&mut geometry) {
                Ok(()) => n += check_geometry(&geometry, feature.geom_type()),
                Err(_) => assert!(geometry.is_empty() && geometry.part_ends().is_empty()),
            }
        }
        assert_eq!(count, layer.feature_count());
    }
    n
}

fn check_geometry(g: &Geometry, kind: GeomType) -> usize {
    assert_eq!(g.kind(), kind);
    let mut prev = 0;
    for &end in g.part_ends() {
        assert!(end > prev);
        prev = end;
    }
    assert_eq!(prev as usize, g.points().len());
    let mut prev = 0;
    for &end in g.polygon_ends() {
        assert!(end > prev);
        prev = end;
    }
    let mut n = 0;
    match kind {
        GeomType::Point => assert!(g.part_ends().len() <= 1),
        GeomType::LineString => assert!(g.lines().all(|l| l.len() >= 2)),
        GeomType::Polygon => {
            assert_eq!(prev as usize, g.part_ends().len());
            for polygon in g.polygons() {
                assert!(polygon.exterior().len() >= 3);
                assert!(polygon.holes().all(|h| h.len() >= 3));
                let starts: Vec<u32> = polygon.hole_starts().collect();
                assert_eq!(starts.len() + 1, polygon.ring_count());
                n += polygon.points().len() + polygon.rings().map(<[_]>::len).sum::<usize>();
            }
        }
        GeomType::Unknown => assert!(g.is_empty()),
    }
    n + g.lines().map(<[_]>::len).sum::<usize>()
}

/// A few real tiles of different sizes, gunzipped once.
fn samples() -> &'static [Vec<u8>] {
    static SAMPLES: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    SAMPLES.get_or_init(|| {
        ["14/2607/5858", "13/1303/2929", "12/651/1464", "14/2608/5860"].into_iter().map(common::tile).collect()
    })
}

/// A small protobuf writer for the well-framed random tiles.
fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_bytes(out: &mut Vec<u8>, field: u64, bytes: &[u8]) {
    put_varint(out, (field << 3) | 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn put_packed(out: &mut Vec<u8>, field: u64, values: &[u32]) {
    let mut packed = Vec::new();
    for &v in values {
        put_varint(&mut packed, u64::from(v));
    }
    put_bytes(out, field, &packed);
}

#[derive(Debug, Clone)]
struct RandomFeature {
    id: Option<u64>,
    geom_type: u64,
    tags: Vec<u32>,
    geometry: Vec<u32>,
}

#[derive(Debug, Clone)]
struct RandomLayer {
    name: String,
    extent: Option<u64>,
    keys: Vec<String>,
    values: Vec<Vec<u8>>,
    features: Vec<RandomFeature>,
}

fn encode_tile(layers: &[RandomLayer]) -> Vec<u8> {
    let mut tile = Vec::new();
    for layer in layers {
        let mut l = Vec::new();
        put_bytes(&mut l, 1, layer.name.as_bytes());
        for f in &layer.features {
            let mut feature = Vec::new();
            if let Some(id) = f.id {
                put_varint(&mut feature, 0x08);
                put_varint(&mut feature, id);
            }
            put_packed(&mut feature, 2, &f.tags);
            put_varint(&mut feature, 0x18);
            put_varint(&mut feature, f.geom_type);
            put_packed(&mut feature, 4, &f.geometry);
            put_bytes(&mut l, 2, &feature);
        }
        for key in &layer.keys {
            put_bytes(&mut l, 3, key.as_bytes());
        }
        for value in &layer.values {
            put_bytes(&mut l, 4, value);
        }
        if let Some(extent) = layer.extent {
            put_varint(&mut l, 0x28);
            put_varint(&mut l, extent);
        }
        put_bytes(&mut tile, 3, &l);
    }
    tile
}

/// Geometry streams biased towards plausible commands and small deltas.
fn geometry_stream() -> impl Strategy<Value = Vec<u32>> {
    let command = (prop_oneof![Just(1u32), Just(2), Just(7), 0u32..8], 0u32..6).prop_map(|(id, n)| id | (n << 3));
    let element = prop_oneof![4 => command, 6 => 0u32..64, 1 => any::<u32>()];
    proptest::collection::vec(element, 0..48)
}

fn value_message() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        "[a-z]{0,8}".prop_map(|s| {
            let mut v = Vec::new();
            put_bytes(&mut v, 1, s.as_bytes());
            v
        }),
        any::<u64>().prop_map(|n| {
            let mut v = vec![0x28];
            put_varint(&mut v, n);
            v
        }),
        any::<f64>().prop_map(|d| {
            let mut v = vec![0x19];
            v.extend(d.to_le_bytes());
            v
        }),
        proptest::collection::vec(any::<u8>(), 0..8),
    ]
}

fn random_feature() -> impl Strategy<Value = RandomFeature> {
    (
        proptest::option::of(any::<u64>()),
        0u64..5,
        proptest::collection::vec(prop_oneof![8 => 0u32..6, 1 => any::<u32>()], 0..10),
        geometry_stream(),
    )
        .prop_map(|(id, geom_type, tags, geometry)| RandomFeature { id, geom_type, tags, geometry })
}

fn random_layer() -> impl Strategy<Value = RandomLayer> {
    (
        "[a-z_]{0,6}",
        proptest::option::of(prop_oneof![Just(0u64), Just(4096), any::<u64>()]),
        proptest::collection::vec("[a-z]{0,4}", 0..5),
        proptest::collection::vec(value_message(), 0..5),
        proptest::collection::vec(random_feature(), 0..8),
    )
        .prop_map(|(name, extent, keys, values, features)| RandomLayer { name, extent, keys, values, features })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn random_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..2048)) {
        decode_everything(&bytes);
    }

    #[test]
    fn random_bytes_after_a_layer_tag(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        // Frame the garbage as a layer, so that it gets past the top level.
        let mut tile = Vec::new();
        put_bytes(&mut tile, 3, &bytes);
        decode_everything(&tile);
    }

    #[test]
    fn random_well_framed_tiles(layers in proptest::collection::vec(random_layer(), 0..4)) {
        decode_everything(&encode_tile(&layers));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn truncated_real_tiles(sample in 0..4usize, cut in any::<proptest::sample::Index>()) {
        let bytes = &samples()[sample];
        decode_everything(&bytes[..cut.index(bytes.len() + 1)]);
    }

    #[test]
    fn corrupted_real_tiles(
        sample in 0..4usize,
        flips in proptest::collection::vec((any::<proptest::sample::Index>(), 1u8..=255), 1..12),
    ) {
        let mut bytes = samples()[sample].clone();
        for (at, mask) in flips {
            let i = at.index(bytes.len());
            bytes[i] ^= mask;
        }
        decode_everything(&bytes);
    }

    #[test]
    fn corrupted_and_truncated_real_tiles(
        sample in 0..4usize,
        at in any::<proptest::sample::Index>(),
        byte in any::<u8>(),
        cut in any::<proptest::sample::Index>(),
    ) {
        let mut bytes = samples()[sample].clone();
        let i = at.index(bytes.len());
        bytes[i] = byte;
        let cut = cut.index(bytes.len() + 1);
        decode_everything(&bytes[cut / 2..cut]);
    }
}

#[test]
fn real_tiles_decode_fully() {
    for bytes in samples() {
        assert!(decode_everything(bytes) > 1000);
    }
}

/// Counts that promise far more data than there is, and huge valid streams, cost linear time.
#[test]
fn no_blowup_on_absurd_counts() {
    let start = Instant::now();
    // A MoveTo claiming 2^29 - 1 points, then a million one-byte parameters.
    let mut geometry = vec![(((1u32 << 29) - 1) << 3) | 1];
    geometry.extend(std::iter::repeat_n(2u32, 1 << 20));
    let feature = RandomFeature { id: Some(1), geom_type: 1, tags: vec![u32::MAX; 1000], geometry: geometry.clone() };
    let mut features = vec![feature.clone(); 4];
    for geom_type in [2, 3] {
        features.push(RandomFeature { geom_type, ..feature.clone() });
    }
    let mut layer = RandomLayer {
        name: "absurd".into(),
        extent: None,
        keys: vec!["k".into(); 1000],
        values: vec![vec![0x0a, 0x7f]; 1000],
        features,
    };
    // Valid and just as large: one ring of half a million points.
    let mut ring = vec![9, 0, 0, (((1u32 << 19) - 1) << 3) | 2];
    for i in 0..(1u32 << 19) - 1 {
        // Zigzag: right along the top, then down the side, then back.
        ring.extend(match i {
            0 => [2 * 4000, 0],
            1 => [0, 2 * 4000],
            _ => [1, 0],
        });
    }
    ring.push(15);
    layer.features.push(RandomFeature { id: None, geom_type: 3, tags: vec![], geometry: ring });
    let bytes = encode_tile(&[layer]);
    decode_everything(&bytes);

    let tile = Tile::parse(&bytes).unwrap();
    let layer = tile.layer("absurd").unwrap().unwrap();
    let mut g = Geometry::new();
    let features: Vec<_> = layer.features().map(Result::unwrap).collect();
    for feature in &features[..features.len() - 1] {
        // Each claims more points than it has. For polygons, every MoveTo point starts (and drops) a ring.
        assert_eq!(feature.geometry(&mut g), Err(level_mvt::Error::UnexpectedEof));
    }
    let ring = features.last().unwrap();
    ring.geometry(&mut g).unwrap();
    assert_eq!(g.points().len(), 1 << 19);
    assert_eq!(g.polygons().len(), 1);
    // Generous: a debug build takes well under a second.
    assert!(start.elapsed().as_secs() < 20, "took {:?}", start.elapsed());
}
