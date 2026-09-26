//! GeoJSON benchmarks: what a worker does for a GeoJSON source. Indexing (parse, project, simplify, cluster) happens
//! once per data set; cutting a tile happens for every tile in view, cold (split from the nearest indexed tile) or
//! warm (already split, only encoded).

use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use level_core::geojson::{ClusterAggregate, ClusterOptions, GeoJsonIndex, GeoJsonOptions};
use level_style::{ClusterOp, Expression, Type};
use serde_json::{Value, json};

/// A deterministic pseudo-random number in 0..1.
fn random(state: &mut u64) -> f64 {
    *state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    (*state >> 11) as f64 / (1u64 << 53) as f64
}

/// `n` points over the contiguous US, denser around a few cities, with a numeric and a string property.
fn points(n: usize) -> Value {
    let mut state = 1;
    let cities = [[-122.68, 45.52], [-73.99, 40.73], [-87.63, 41.88], [-118.24, 34.05], [-95.37, 29.76]];
    let features: Vec<Value> = (0..n)
        .map(|i| {
            let [lng, lat] = if i % 2 == 0 {
                let [clng, clat] = cities[i % cities.len()];
                // Gaussian-ish around the city, about 20 km.
                let spread = |s: &mut u64| (random(s) + random(s) + random(s) - 1.5) * 0.3;
                [clng + spread(&mut state), clat + spread(&mut state)]
            } else {
                [-125.0 + random(&mut state) * 58.0, 25.0 + random(&mut state) * 24.0]
            };
            let kind = ["a", "b", "c"][i % 3];
            json!({ "type": "Feature", "id": i, "properties": { "severity": i % 5, "kind": kind },
                    "geometry": { "type": "Point", "coordinates": [lng, lat] } })
        })
        .collect();
    json!({ "type": "FeatureCollection", "features": features })
}

/// `n` polygons (wobbly circles of 200 vertices, about 1 km across) and `n` lines (random walks of 500 vertices)
/// around Portland.
fn shapes(n: usize) -> Value {
    let mut state = 7;
    let mut features = Vec::with_capacity(2 * n);
    for i in 0..n {
        let (cx, cy) = (-122.9 + random(&mut state) * 0.5, 45.3 + random(&mut state) * 0.4);
        let mut ring: Vec<[f64; 2]> = (0..200)
            .map(|k| {
                let angle = f64::from(k) / 200.0 * std::f64::consts::TAU;
                let r = 0.005 * (1.0 + 0.2 * random(&mut state));
                [cx + r * angle.cos(), cy + r * angle.sin() * 0.7]
            })
            .collect();
        ring.push(ring[0]);
        features.push(json!({ "type": "Feature", "id": 2 * i, "properties": { "name": format!("area {i}") },
                              "geometry": { "type": "Polygon", "coordinates": [ring] } }));
        let (mut x, mut y) = (-122.9 + random(&mut state) * 0.5, 45.3 + random(&mut state) * 0.4);
        let line: Vec<[f64; 2]> = (0..500)
            .map(|_| {
                x += (random(&mut state) - 0.5) * 0.002;
                y += (random(&mut state) - 0.5) * 0.002;
                [x, y]
            })
            .collect();
        features.push(json!({ "type": "Feature", "id": 2 * i + 1, "properties": { "name": format!("path {i}") },
                              "geometry": { "type": "LineString", "coordinates": line } }));
    }
    json!({ "type": "FeatureCollection", "features": features })
}

fn clustered() -> GeoJsonOptions {
    let aggregate = |name: &str, op, value: &str| ClusterAggregate {
        name: name.into(),
        op,
        value: Expression::compile(value, if op == ClusterOp::Any { Type::Bool } else { Type::Number }).unwrap(),
    };
    GeoJsonOptions {
        cluster: Some(ClusterOptions {
            radius: 50.0,
            max_zoom: 17,
            aggregates: vec![
                aggregate("worst", ClusterOp::Max, "severity"),
                aggregate("any_a", ClusterOp::Any, "kind == 'a'"),
            ],
        }),
        ..GeoJsonOptions::default()
    }
}

/// The tile of zoom `z` holding `[lng, lat]`.
fn tile_of(z: u8, lng: f64, lat: f64) -> (u32, u32) {
    let p = level_geo::MercatorPoint::from_lng_lat(level_geo::LngLat::new(lng, lat));
    let n = f64::from(z).exp2();
    ((p.x * n) as u32, (p.y * n) as u32)
}

fn geojson(c: &mut Criterion) {
    let points = points(100_000);
    let text = points.to_string();
    let options = clustered();
    c.bench_function("geojson: 100k points, parse text + index + cluster (z0–17)", |b| {
        b.iter(|| black_box(GeoJsonIndex::from_slice(black_box(text.as_bytes()), &options).unwrap()))
    });
    c.bench_function("geojson: 100k points, index + cluster from a parsed value", |b| {
        b.iter(|| black_box(GeoJsonIndex::new(black_box(&points), &options).unwrap()))
    });
    c.bench_function("geojson: 100k points, index without clustering", |b| {
        b.iter(|| black_box(GeoJsonIndex::new(black_box(&points), &GeoJsonOptions::default()).unwrap()))
    });
    let index = GeoJsonIndex::new(&points, &options).unwrap();
    for z in [4u8, 10, 14] {
        let (x, y) = tile_of(z, -122.68, 45.52);
        c.bench_function(&format!("geojson: 100k clustered points, z{z} tile over Portland"), |b| {
            b.iter(|| black_box(index.tile(z, x, y)))
        });
    }

    let shapes = shapes(1_000);
    let options = GeoJsonOptions::default();
    c.bench_function("geojson: 1k polygons (200 vertices) + 1k lines (500 vertices), index", |b| {
        b.iter(|| black_box(GeoJsonIndex::new(black_box(&shapes), &options).unwrap()))
    });
    let (x, y) = tile_of(14, -122.68, 45.52);
    c.bench_function("geojson: shapes, first z14 tile of a fresh index (splits from z0)", |b| {
        b.iter_batched(
            || GeoJsonIndex::new(&shapes, &options).unwrap(),
            |index| black_box(index.tile(14, x, y)),
            BatchSize::LargeInput,
        )
    });
    let index = GeoJsonIndex::new(&shapes, &options).unwrap();
    black_box(index.tile(14, x, y));
    c.bench_function("geojson: shapes, z14 tile already split (encoding only)", |b| {
        b.iter(|| black_box(index.tile(14, x, y)))
    });
    let (x, y) = tile_of(15, -122.68, 45.52);
    c.bench_function("geojson: shapes, z15 tile next to a split z14", |b| {
        b.iter_batched(
            || {
                let index = GeoJsonIndex::new(&shapes, &options).unwrap();
                black_box(index.tile(14, x / 2, y / 2));
                index
            },
            |index| black_box(index.tile(15, x, y)),
            BatchSize::LargeInput,
        )
    });
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(20);
    targets = geojson
}
criterion_main!(benches);
