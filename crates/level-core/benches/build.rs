//! Tile build benchmarks with the built-in Level Light style: what a worker does for each tile (decode the layers the
//! style reads, filter, evaluate per-feature paint, tessellate fills, outlines and lines, and lay out labels).
//! docs/PLAN.md §9 (L2) asks for ≤ 15 ms per tile on the Pixel; the densest fixture is downtown Portland at z14.

use std::hint::black_box;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use criterion::{Criterion, criterion_group, criterion_main};
use level_core::bucket::{BuildSpec, Builder, LayerBuildKind};
use level_core::symbol::SymbolResources;
use level_style::Style;
use level_text::FontLibrary;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/openmaptiles")
}

fn tile(z: u8, x: u32, y: u32) -> Vec<u8> {
    let gz = std::fs::read(fixtures().join(format!("{z}/{x}/{y}.pbf.gz"))).expect("fixture");
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut bytes).expect("gzip");
    bytes
}

/// Every fixture tile at `z`.
fn tiles_at(z: u8) -> Vec<Vec<u8>> {
    let mut tiles = Vec::new();
    for x in std::fs::read_dir(fixtures().join(z.to_string())).expect("zoom folder") {
        let x = x.expect("entry").path();
        for y in std::fs::read_dir(&x).expect("x folder") {
            let y = y.expect("entry").path();
            let gz = std::fs::read(&y).expect("fixture");
            let mut bytes = Vec::new();
            flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut bytes).expect("gzip");
            tiles.push(bytes);
        }
    }
    tiles
}

fn fonts() -> Arc<FontLibrary> {
    Arc::new(FontLibrary::with_builtin_fonts())
}

/// Level Light, with labels in a shared atlas.
fn level_light(theme: Option<&str>, fonts: &Arc<FontLibrary>) -> BuildSpec {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../styles/level-light.jsonc"))
        .expect("Level Light");
    let style = Style::from_jsonc(&text).expect("valid style");
    let mut spec = BuildSpec::for_source(&style, "openmaptiles", Arc::new(style.palette(theme)));
    spec.symbols = Some(Arc::new(SymbolResources::new(fonts.clone())));
    spec
}

/// A circle layer over the `poi` source layer, with `paint` (the layer's other keys, as a JSON object).
fn circles(paint: &str) -> BuildSpec {
    let layer = paint.trim().strip_prefix('{').expect("an object");
    let text = format!(
        r##"{{ "version": 1, "sources": {{ "openmaptiles": {{ "type": "vector", "tiles": ["https://t/{{z}}/{{x}}/{{y}}"] }} }},
            "colors": {{ "food": "#b03a2e", "other": "#1f3b73" }},
            "layers": [{{ "id": "pois", "type": "circle", "source": "openmaptiles", "source_layer": "poi", {layer} ] }}"##
    );
    let style = Style::from_jsonc(&text).expect("valid style");
    BuildSpec::for_source(&style, "openmaptiles", Arc::new(style.palette(None)))
}

fn build(c: &mut Criterion) {
    let fonts = fonts();
    let spec = level_light(None, &fonts);
    let mut builder = Builder::new();

    let densest = tile(14, 2608, 5860);
    c.bench_function("level light: densest z14 tile (downtown Portland)", |b| {
        b.iter(|| black_box(builder.build(&spec, black_box(&densest), 14.0).unwrap()));
    });
    // The same tile over-zoomed: rebuilt for zoom 16, as for zoom-sampled paint beyond the source's maximum zoom.
    c.bench_function("level light: densest z14 tile, built for z16", |b| {
        b.iter(|| black_box(builder.build(&spec, black_box(&densest), 16.0).unwrap()));
    });
    for z in [14u8, 12, 10] {
        let tiles = tiles_at(z);
        c.bench_function(&format!("level light: every z{z} fixture ({} tiles), per tile", tiles.len()), |b| {
            b.iter_custom(|iterations| {
                let start = std::time::Instant::now();
                for _ in 0..iterations {
                    for bytes in &tiles {
                        black_box(builder.build(&spec, black_box(bytes), f64::from(z)).unwrap());
                    }
                }
                start.elapsed() / tiles.len() as u32
            });
        });
    }
    let dark = level_light(Some("dark"), &fonts);
    c.bench_function("level light dark: densest z14 tile", |b| {
        b.iter(|| black_box(builder.build(&dark, black_box(&densest), 14.0).unwrap()));
    });
    // Where the time goes: the fill layers (with their outlines), the line layers and the labels on their own.
    let kind = |kind: &LayerBuildKind| match kind {
        LayerBuildKind::Fill { .. } => "fill layers",
        LayerBuildKind::Line { .. } => "line layers",
        LayerBuildKind::Symbol(_) => "labels",
        LayerBuildKind::Circle { .. } => "circle layers",
    };
    for name in ["fill layers", "line layers", "labels"] {
        let mut part = spec.clone();
        part.layers.retain(|layer| kind(&layer.kind) == name);
        c.bench_function(&format!("level light: densest z14 tile, {name} only"), |b| {
            b.iter(|| black_box(builder.build(&part, black_box(&densest), 14.0).unwrap()));
        });
    }
    // Circles at every point of interest (Level Light has none; the densest tile has 2655): with paint that is the same
    // for every circle; with radius, colours, opacity, stroke, shadow and order per feature (radius and stroke also by
    // zoom); and with one per-feature property or the order alone.
    for (name, style) in [
        (
            "plain",
            r##"{ "radius": 5, "color": "#d6336c", "stroke_width": 1.5, "stroke_color": "#ffffff", "shadow": {} }"##,
        ),
        (
            "data-driven",
            r##"{ "radius": "interpolate(linear, zoom, 14 => rank, 18 => rank * 3)",
                "color": "match(class, ['cafe', 'restaurant'] => @food, _ => @other)", "opacity": "rank > 20 ? 0.6 : 1",
                "stroke_width": "interpolate(linear, zoom, 14 => 1, 18 => rank / 10)", "stroke_color": "#ffffff",
                "shadow": { "color": "class == 'cafe' ? #00000060 : #00000030", "offset": "[0, rank / 20]" },
                "sort_key": "-rank" }"##,
        ),
        ("radius by feature", r##"{ "radius": "rank" }"##),
        ("order by feature", r##"{ "sort_key": "-rank" }"##),
    ] {
        let spec = circles(style);
        c.bench_function(&format!("circles, {name}: densest z14 tile"), |b| {
            b.iter(|| black_box(builder.build(&spec, black_box(&densest), 14.0).unwrap()));
        });
    }
    // Labels with an empty atlas: every glyph rasterised (the first tiles after start-up).
    c.bench_function("level light: densest z14 tile, labels with every glyph new", |b| {
        b.iter_batched(
            || level_light(None, &fonts),
            |mut cold| {
                cold.layers.retain(|layer| matches!(layer.kind, LayerBuildKind::Symbol(_)));
                black_box(builder.build(&cold, black_box(&densest), 14.0).unwrap())
            },
            criterion::BatchSize::SmallInput,
        );
    });
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(30);
    targets = build
}
criterion_main!(benches);
