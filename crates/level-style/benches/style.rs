//! Style benchmarks: filtering tile features, evaluating interpolations and other hot expressions, and loading a
//! realistic 63-layer style.
//!
//! Run with `cargo bench -p level-style`.

use std::hint::black_box;

use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use level_style::{
    Color, EvalContext, Expression, FeatureAccess, GeometryType, LayerKind, SimpleFeature, Style, Type, Value,
};

const REALISTIC: &str = include_str!("../tests/data/openmaptiles.jsonc");

const FEATURES: usize = 10_000;

/// 10 000 road features like those of an OpenMapTiles `transportation` layer, from a fixed pseudo-random sequence.
fn road_features() -> Vec<SimpleFeature> {
    const CLASSES: [&str; 9] =
        ["motorway", "trunk", "primary", "secondary", "tertiary", "minor", "service", "path", "rail"];
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    (0..FEATURES)
        .map(|i| {
            let r = next();
            let mut feature = SimpleFeature::new(GeometryType::Line)
                .with_id(i as f64)
                .with("class", CLASSES[(r % 9) as usize])
                .with("oneway", (r >> 8) % 2 == 0)
                .with("layer", ((r >> 12) % 3) as f64)
                .with("name", format!("Street {i}"))
                .with("name:de", format!("Straße {i}"))
                .with("rank", ((r >> 16) % 10) as f64);
            match (r >> 20) % 4 {
                0 => feature = feature.with("brunnel", "bridge"),
                1 => feature = feature.with("brunnel", "tunnel"),
                _ => {}
            }
            feature
        })
        .collect()
}

/// A decoded vector tile layer, laid out like MVT: shared key and value tables, and per-feature tag pairs in one
/// buffer. This is how the tile decoder hands features to filters.
struct TileLayer {
    keys: Vec<String>,
    values: Vec<Value<'static>>,
    tags: Vec<u32>,
    features: Vec<(usize, usize)>,
}

impl TileLayer {
    fn new(features: &[SimpleFeature]) -> TileLayer {
        let mut layer = TileLayer { keys: Vec::new(), values: Vec::new(), tags: Vec::new(), features: Vec::new() };
        let mut keys = std::collections::HashMap::new();
        let mut values = std::collections::HashMap::new();
        for feature in features {
            let start = layer.tags.len();
            for (key, value) in &feature.properties {
                let k = *keys.entry(key.clone()).or_insert_with(|| {
                    layer.keys.push(key.clone());
                    layer.keys.len() as u32 - 1
                });
                let v = *values.entry(format!("{value:?}")).or_insert_with(|| {
                    layer.values.push(value.clone());
                    layer.values.len() as u32 - 1
                });
                layer.tags.extend([k, v]);
            }
            layer.features.push((start, layer.tags.len()));
        }
        layer
    }

    fn feature(&self, index: usize) -> TileFeature<'_> {
        let (start, end) = self.features[index];
        TileFeature { layer: self, tags: &self.tags[start..end], id: index }
    }
}

struct TileFeature<'a> {
    layer: &'a TileLayer,
    tags: &'a [u32],
    id: usize,
}

impl FeatureAccess for TileFeature<'_> {
    fn property(&self, key: &str) -> Option<Value<'_>> {
        let pair = self.tags.chunks_exact(2).find(|pair| self.layer.keys[pair[0] as usize] == key)?;
        Some(self.layer.values[pair[1] as usize].reborrow())
    }

    fn id(&self) -> Option<Value<'_>> {
        Some(Value::Number(self.id as f64))
    }

    fn geometry_type(&self) -> GeometryType {
        GeometryType::Line
    }
}

fn filter(c: &mut Criterion) {
    let simple = road_features();
    let tile = TileLayer::new(&simple);
    let palette = level_style::Palette::new();
    let mut group = c.benchmark_group("filter");
    group.throughput(Throughput::Elements(FEATURES as u64));
    for (name, source) in [
        ("class_in_and_brunnel", "class in ['primary', 'secondary', 'tertiary'] && brunnel != 'tunnel'"),
        (
            "match_class",
            "match(class, ['motorway', 'trunk'] => true, ['primary', 'secondary'] => rank < 5, _ => false)",
        ),
        ("zoom_or_rank", "zoom >= 12 || rank <= 3"),
    ] {
        let expression = Expression::compile(source, Type::Bool).unwrap();
        let matched = (0..FEATURES)
            .filter(|&i| {
                let feature = tile.feature(i);
                expression.eval_bool(&EvalContext::new(&palette).with_zoom(10.0).with_feature(&feature)) == Some(true)
            })
            .count();
        assert!(matched > 0 && matched < FEATURES, "{name}: {matched}");
        group.bench_function(format!("{name}/10k_features"), |b| {
            b.iter(|| {
                let mut kept = 0usize;
                for i in 0..FEATURES {
                    let feature = tile.feature(i);
                    let cx = EvalContext::new(&palette).with_zoom(10.0).with_feature(&feature);
                    kept += usize::from(expression.eval_bool(&cx) == Some(true));
                }
                black_box(kept)
            });
        });
    }
    // The lower bound: the first filter written by hand against the same features, through `dyn FeatureAccess` as
    // the engine sees them, to separate the cost of the expression engine from the cost of the property lookups.
    group.bench_function("handwritten_baseline/10k_features", |b| {
        b.iter(|| {
            let mut kept = 0usize;
            for i in 0..FEATURES {
                let feature = tile.feature(i);
                let feature: &dyn FeatureAccess = black_box(&feature);
                let class = feature.property("class");
                let class = class.as_ref().and_then(Value::as_str);
                let keep = matches!(class, Some("primary" | "secondary" | "tertiary"))
                    && feature.property("brunnel").as_ref().and_then(Value::as_str) != Some("tunnel");
                kept += usize::from(keep);
            }
            black_box(kept)
        });
    });
    // The first filter against `SimpleFeature`s: every property a separate allocation, so memory-bound.
    let expression =
        Expression::compile("class in ['primary', 'secondary', 'tertiary'] && brunnel != 'tunnel'", Type::Bool)
            .unwrap();
    group.bench_function("class_in_and_brunnel/10k_simple_features", |b| {
        b.iter(|| {
            let mut kept = 0usize;
            for feature in &simple {
                let cx = EvalContext::new(&palette).with_zoom(10.0).with_feature(feature);
                kept += usize::from(expression.eval_bool(&cx) == Some(true));
            }
            black_box(kept)
        });
    });
    // A layer of the realistic style, as the tile builder calls it: zoom range, then filter.
    let style = Style::from_jsonc(REALISTIC).unwrap();
    let layer = style.layer("road-secondary").unwrap();
    let palette = style.palette(None);
    group.bench_function("layer_matches/10k_features", |b| {
        b.iter(|| {
            let mut kept = 0usize;
            for i in 0..FEATURES {
                let feature = tile.feature(i);
                kept += usize::from(layer.matches(&EvalContext::new(&palette).with_zoom(14.0).with_feature(&feature)));
            }
            black_box(kept)
        });
    });
    group.finish();
}

fn interpolate(c: &mut Criterion) {
    let style = Style::from_jsonc(REALISTIC).unwrap();
    let palette = style.palette(None);
    let feature =
        SimpleFeature::new(GeometryType::Line).with("class", "primary").with("rank", 3.0).with("name", "Main");
    let mut group = c.benchmark_group("eval");
    let cases: [(&str, &str, Type); 7] = [
        ("interpolate_exp_number", "interpolate(exp(1.5), zoom, 5 => 0.5, 10 => 1, 14 => 4, 18 => 12)", Type::Number),
        ("interpolate_linear_number", "interpolate(linear, zoom, 10 => 1, 14 => 3, 18 => 8)", Type::Number),
        ("interpolate_bezier_number", "interpolate(bezier(0.42, 0, 0.58, 1), zoom, 10 => 1, 18 => 8)", Type::Number),
        (
            "interpolate_palette_colors",
            "interpolate(linear, zoom, 10 => @water, 16 => mix(@water, @land, 0.5))",
            Type::Color,
        ),
        (
            "interpolate_feature_stops",
            "interpolate(linear, zoom, 10 => get('rank') ?? 1, 16 => (get('rank') ?? 1) * 4)",
            Type::Number,
        ),
        ("step_zoom", "step(zoom, 0, 8 => 1, 10 => 2, 12 => 3, 14 => 4, 16 => 5)", Type::Number),
        ("match_class_12_arms", MATCH_12, Type::Number),
    ];
    for (name, source, ty) in cases {
        let expression = style.compile_expression(source, ty).unwrap();
        let cx = EvalContext::new(&palette).with_zoom(13.7).with_feature(&feature);
        match ty {
            Type::Color => {
                assert!(expression.eval_color(&cx).is_some());
                group.bench_function(name, |b| b.iter(|| black_box(expression.eval_color(black_box(&cx)))));
            }
            _ => {
                assert!(expression.eval_number(&cx).is_some());
                group.bench_function(name, |b| b.iter(|| black_box(expression.eval_number(black_box(&cx)))));
            }
        }
    }
    let localized = Expression::compile("localized_name()", Type::String).unwrap();
    let named =
        SimpleFeature::new(GeometryType::Point).with("name", "Wien").with("name:en", "Vienna").with("name:de", "Wien");
    let cx = EvalContext::new(&palette).with_feature(&named).with_language("de-AT");
    group.bench_function("localized_name", |b| b.iter(|| black_box(localized.eval_str(black_box(&cx)))));

    // Typed properties as the renderer reads them: a zoom-only width and a colour, per frame.
    let road = style.layer("road-secondary").unwrap();
    let LayerKind::Line(line) = &road.kind else { panic!("road-secondary is a line layer") };
    let cx = EvalContext::new(&palette).with_zoom(13.7);
    group.bench_function("property_width", |b| b.iter(|| black_box(line.paint.width.eval(black_box(&cx)))));
    group.bench_function("property_color", |b| b.iter(|| black_box(line.paint.color.eval(black_box(&cx)))));
    let dark = style.palette(Some("dark"));
    group.bench_function("palette_lerp_theme", |b| {
        b.iter(|| black_box(level_style::Palette::lerp(black_box(&palette), black_box(&dark), 0.3)))
    });
    group.bench_function("color_lerp", |b| {
        let (from, to) = (Color::new(0.1, 0.2, 0.3, 1.0), Color::new(0.9, 0.8, 0.7, 0.5));
        b.iter(|| black_box(black_box(from).lerp(black_box(to), 0.25)))
    });
    group.finish();
}

const MATCH_12: &str = "match(class, 'motorway' => 12, 'trunk' => 11, 'primary' => 10, 'secondary' => 9, \
    'tertiary' => 8, 'minor' => 7, 'service' => 6, 'track' => 5, 'path' => 4, 'rail' => 3, 'ferry' => 2, \
    'aerialway' => 1, _ => 0)";

fn parse(c: &mut Criterion) {
    let layers = Style::from_jsonc(REALISTIC).unwrap().layers().len();
    assert!(layers >= 60);
    let mut group = c.benchmark_group("parse");
    group.throughput(Throughput::Bytes(REALISTIC.len() as u64));
    group.bench_function(format!("openmaptiles_{layers}_layers"), |b| {
        b.iter(|| black_box(Style::from_jsonc(black_box(REALISTIC)).unwrap()))
    });
    group.finish();

    let mut group = c.benchmark_group("compile");
    group.bench_function("filter_expression", |b| {
        b.iter(|| {
            black_box(Expression::compile(
                black_box("class in ['primary', 'secondary'] && brunnel != 'tunnel'"),
                Type::Bool,
            ))
        })
    });
    group.bench_function("match_12_arms", |b| {
        b.iter(|| black_box(Expression::compile(black_box(MATCH_12), Type::Number)))
    });
    group.finish();

    let style = Style::from_jsonc(REALISTIC).unwrap();
    c.bench_function("edit/set_layer_property", |b| {
        b.iter_batched(
            || style.clone(),
            |mut style| black_box(style.set_layer_property("road-secondary", "width", serde_json::json!(3))),
            BatchSize::SmallInput,
        )
    });
}

criterion_group!(benches, filter, interpolate, parse);
criterion_main!(benches);
