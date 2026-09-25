//! Building fill buckets from the real OpenMapTiles fixtures (downtown Portland).

use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;

use level_core::bucket::{BuildSpec, Builder, FillSpec};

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

fn fill(layer: u32, source_layer: &str) -> FillSpec {
    FillSpec { layer, source_layer: source_layer.into(), filter: None }
}

fn spec() -> BuildSpec {
    BuildSpec {
        fills: vec![fill(0, "landcover"), fill(1, "landuse"), fill(2, "park"), fill(3, "water"), fill(4, "building")],
    }
}

#[test]
fn builds_every_fixture_with_valid_buffers() {
    let mut builder = Builder::new();
    let spec = spec();
    let mut water_tiles = 0;
    let mut building_triangles = 0;
    for ((x, y), bytes) in z14_fixtures() {
        let buckets = builder.build(&spec, &bytes).unwrap_or_else(|e| panic!("14/{x}/{y}: {e}"));
        let vertex_count = buckets.fill.vertices.len() as u32;
        assert!(buckets.fill.indices.len().is_multiple_of(3));
        assert!(buckets.fill.indices.iter().all(|&i| i < vertex_count), "14/{x}/{y}: index out of range");
        // Ranges are sorted by layer, non-empty, whole triangles, and disjoint.
        assert!(buckets.fill_layers.windows(2).all(|w| w[0].layer < w[1].layer));
        let mut by_position: Vec<_> = buckets.fill_layers.iter().map(|r| r.indices.clone()).collect();
        by_position.sort_by_key(|r| r.start);
        for (i, range) in by_position.iter().enumerate() {
            assert!(!range.is_empty() && range.len().is_multiple_of(3));
            assert!(range.end as usize <= buckets.fill.indices.len());
            if let Some(next) = by_position.get(i + 1) {
                assert!(range.end <= next.start, "14/{x}/{y}: overlapping ranges");
            }
        }
        // Everything is in (or just around) the tile, within the MVT buffer.
        assert!(buckets.fill.vertices.iter().all(|&[x, y]| (-4096..8192).contains(&x) && (-4096..8192).contains(&y)));
        if buckets.fill_layers.iter().any(|r| r.layer == 3) {
            water_tiles += 1;
        }
        building_triangles +=
            buckets.fill_layers.iter().filter(|r| r.layer == 4).map(|r| r.indices.len() / 3).sum::<usize>();
        assert_eq!(buckets.skipped_features, 0, "14/{x}/{y}: real tiles decode cleanly");
    }
    assert!(water_tiles >= 4, "the Willamette crosses these tiles (found water in {water_tiles})");
    assert!(building_triangles > 10_000, "downtown has lots of buildings ({building_triangles} triangles)");
}

#[test]
fn filters_select_features() {
    let bytes = fixture(14, 2608, 5859);
    let mut builder = Builder::new();
    let all = builder.build(&BuildSpec { fills: vec![fill(0, "landuse")] }, &bytes).unwrap();
    assert!(!all.is_empty());

    let none = FillSpec { filter: Some(Arc::new(|_| false)), ..fill(0, "landuse") };
    let built = builder.build(&BuildSpec { fills: vec![none] }, &bytes).unwrap();
    assert!(built.is_empty() && built.fill_layers.is_empty());

    let some = FillSpec {
        filter: Some(Arc::new(|f| f.property("class").and_then(|v| v.as_str()) == Some("residential"))),
        ..fill(0, "landuse")
    };
    let built = builder.build(&BuildSpec { fills: vec![some] }, &bytes).unwrap();
    assert!(built.fill.indices.len() < all.fill.indices.len());
}

#[test]
fn layers_sharing_a_source_layer_each_get_their_range() {
    let bytes = fixture(14, 2608, 5859);
    let mut builder = Builder::new();
    let built = builder.build(&BuildSpec { fills: vec![fill(7, "water"), fill(2, "water")] }, &bytes).unwrap();
    let [first, second] = &built.fill_layers[..] else { panic!("two ranges: {:?}", built.fill_layers) };
    assert_eq!((first.layer, second.layer), (2, 7));
    assert_eq!(first.indices.len(), second.indices.len());
    assert!(!first.indices.is_empty());
}

#[test]
fn missing_layers_and_empty_specs_build_nothing() {
    let bytes = fixture(14, 2608, 5859);
    let mut builder = Builder::new();
    assert!(builder.build(&BuildSpec { fills: vec![fill(0, "no-such-layer")] }, &bytes).unwrap().is_empty());
    assert!(builder.build(&BuildSpec::default(), &bytes).unwrap().is_empty());
}

#[test]
fn garbage_never_panics() {
    let mut builder = Builder::new();
    let spec = spec();
    let real = fixture(14, 2608, 5859);
    // Truncations and bit flips of a real tile.
    for cut in (0..real.len()).step_by(997) {
        let _ = builder.build(&spec, &real[..cut]);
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
        let _ = builder.build(&spec, &bytes);
    }
}
