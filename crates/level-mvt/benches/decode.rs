//! Decode benchmarks on the densest fixture: downtown Portland at z14 (369 KB of protobuf, 7,100 features).

use std::hint::black_box;
use std::io::Read;
use std::path::Path;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use level_mvt::{Geometry, Tile};

/// Layers a typical style draws only as labels, or not at all.
const NON_RENDER: [&str; 4] = ["poi", "housenumber", "mountain_peak", "aerodrome_label"];

fn densest_tile() -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/openmaptiles/14/2608/5860.pbf.gz");
    let gz = std::fs::read(path).expect("fixture");
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut bytes).expect("gzip");
    bytes
}

/// What a bucket builder does: for every render layer, resolve `class` once, then read it and decode the geometry
/// (with ring grouping) of every feature.
fn render_layers(bytes: &[u8], geometry: &mut Geometry) -> usize {
    let tile = Tile::parse(bytes).unwrap();
    let mut n = 0;
    for name in tile.layer_names() {
        if NON_RENDER.contains(&name) {
            continue;
        }
        let layer = tile.layer(name).unwrap().unwrap();
        let class = layer.key_index("class");
        for feature in layer.features() {
            let feature = feature.unwrap();
            if let Some(class) = class.and_then(|k| feature.property_by_index(k)).and_then(|v| v.as_str()) {
                n += class.len();
            }
            feature.geometry(geometry).unwrap();
            n += geometry.points().len();
        }
    }
    n
}

/// Everything: every layer, feature, property and geometry.
fn full_decode(bytes: &[u8], geometry: &mut Geometry) -> usize {
    let tile = Tile::parse(bytes).unwrap();
    let mut n = 0;
    for layer in tile.layers() {
        let layer = layer.unwrap();
        for feature in layer.features() {
            let feature = feature.unwrap();
            n += feature.properties().count();
            feature.geometry(geometry).unwrap();
            n += geometry.points().len() + geometry.polygon_ends().len();
        }
    }
    n
}

fn decode(c: &mut Criterion) {
    let bytes = densest_tile();
    let mut group = c.benchmark_group("z14_downtown");
    group.throughput(Throughput::Bytes(bytes.len() as u64));

    // The top-level scan: layer names and slices only.
    group.bench_function("parse_tile", |b| b.iter(|| Tile::parse(black_box(&bytes)).unwrap().len()));

    // Every layer's key and value tables and feature count: the cost of eager value tables.
    group.bench_function("parse_all_layers", |b| {
        b.iter(|| {
            let tile = Tile::parse(black_box(&bytes)).unwrap();
            tile.layers().map(|layer| layer.unwrap().feature_count()).sum::<usize>()
        })
    });

    // A reused geometry, as a worker thread keeps one.
    let mut geometry = Geometry::new();
    group.bench_function("render_layers", |b| b.iter(|| render_layers(black_box(&bytes), &mut geometry)));
    group.bench_function("full_decode", |b| b.iter(|| full_decode(black_box(&bytes), &mut geometry)));
    group.finish();
}

criterion_group!(benches, decode);
criterion_main!(benches);
