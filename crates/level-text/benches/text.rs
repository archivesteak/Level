//! Text benchmarks: shaping, SDF generation, point layout with line breaking, line labels and atlas packing.

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use level_text::{
    AtlasConfig, FontId, FontLibrary, GlyphAtlas, GlyphKey, GlyphRasterizer, LineLabelShape, PointLayoutOptions,
    ShapeOptions, ShapedRun, Shaper, TextLayout,
};

const NOTO_MEDIUM: &[u8] = include_bytes!("../../../assets/fonts/NotoSans-Medium.ttf");
const FAMILJEN_MEDIUM: &[u8] = include_bytes!("../../../fixtures/fonts/FamiljenGrotesk-Medium.ttf");

struct Fonts {
    library: FontLibrary,
    familjen: FontId,
    noto: FontId,
}

fn fonts() -> Fonts {
    let mut library = FontLibrary::new();
    let familjen = library.add_static(FAMILJEN_MEDIUM).unwrap();
    let noto = library.add_static(NOTO_MEDIUM).unwrap();
    Fonts { library, familjen, noto }
}

/// 300 street-name-like strings.
fn street_names() -> Vec<String> {
    const PREFIXES: [&str; 6] = ["", "North ", "Southeast ", "Northwest ", "East ", "SW "];
    const NAMES: [&str; 20] = [
        "Hawthorne",
        "Belmont",
        "Division",
        "Stark",
        "Burnside",
        "Alberta",
        "Mississippi",
        "Williams",
        "Sandy",
        "Broadway",
        "Martin Luther King Jr",
        "Cesar E Chavez",
        "Foster",
        "Powell",
        "Woodstock",
        "Glisan",
        "Lombard",
        "Killingsworth",
        "Macadam",
        "Vista",
    ];
    const SUFFIXES: [&str; 5] = [" Street", " Avenue", " Boulevard", " Road", " Parkway"];
    (0..300).map(|i| format!("{}{}{}", PREFIXES[i % 6], NAMES[i % 20], SUFFIXES[(i / 7) % 5])).collect()
}

/// 300 labels mixing scripts, so fallback and bidi run: a third Latin, a third Greek/Cyrillic (fallback to Noto),
/// a third with Hebrew (bidi).
fn mixed_names() -> Vec<String> {
    const NAMES: [&str; 6] =
        ["Café Москва", "Αθήνα / Athens", "Київ", "Tel Aviv תל אביב", "Rue de l'Église", "שוק הכרמל Market"];
    (0..300).map(|i| format!("{} {}", NAMES[i % 6], i)).collect()
}

fn shaping(c: &mut Criterion) {
    let fonts = fonts();
    let stack = [fonts.familjen, fonts.noto];
    let mut group = c.benchmark_group("shape");
    for (name, texts) in [("300 street names", street_names()), ("300 mixed-script names", mixed_names())] {
        group.throughput(Throughput::Elements(texts.len() as u64));
        group.bench_function(name, |b| {
            let mut shaper = Shaper::new();
            let mut run = ShapedRun::new();
            b.iter(|| {
                for text in &texts {
                    shaper.shape_into(&fonts.library, text, &stack, &ShapeOptions::default(), &mut run);
                    black_box(&run);
                }
            });
        });
    }
    group.finish();
}

fn sdf(c: &mut Criterion) {
    let fonts = fonts();
    let mut group = c.benchmark_group("sdf");
    // Every ASCII and Latin-1 glyph: what the engine pre-warms.
    let glyphs: Vec<u32> = ('!'..='~')
        .chain('\u{00A1}'..='\u{00FF}')
        .filter_map(|ch| fonts.library.glyph_for_char(fonts.familjen, ch))
        .collect();
    group.throughput(Throughput::Elements(glyphs.len() as u64));
    group.bench_function(BenchmarkId::new("latin glyphs", glyphs.len()), |b| {
        let mut rasterizer = GlyphRasterizer::new();
        b.iter(|| {
            for &glyph in &glyphs {
                black_box(rasterizer.rasterize(&fonts.library, fonts.familjen, glyph).unwrap());
            }
        });
    });
    group.throughput(Throughput::Elements(1));
    for ch in ['A', '@'] {
        let glyph = fonts.library.glyph_for_char(fonts.familjen, ch).unwrap();
        let mut rasterizer = GlyphRasterizer::new();
        group.bench_function(BenchmarkId::new("glyph", ch), |b| {
            b.iter(|| black_box(rasterizer.rasterize(&fonts.library, fonts.familjen, glyph).unwrap()));
        });
        // For comparison: the distance transform of sdf_glyph_renderer alone, on a bitmap of the same size (it
        // allocates for every row and column and divides on its critical path).
        let bitmap = rasterizer.rasterize(&fonts.library, fonts.familjen, glyph).unwrap();
        let alpha: Vec<u8> = bitmap.data.iter().map(|&value| if value >= 191 { 255 } else { 0 }).collect();
        let (width, height) = (bitmap.width as usize - 12, bitmap.height as usize - 12);
        group.bench_function(BenchmarkId::new("sdf_glyph_renderer transform only", ch), |b| {
            b.iter(|| {
                let bitmap = sdf_glyph_renderer::BitmapGlyph::new(alpha.clone(), width, height, 6).unwrap();
                black_box(sdf_glyph_renderer::clamp_to_u8(&bitmap.render_sdf(8), 0.25).unwrap())
            });
        });
    }
    group.finish();
}

fn layout(c: &mut Criterion) {
    let fonts = fonts();
    let stack = [fonts.familjen, fonts.noto];
    let texts = street_names();
    let mut group = c.benchmark_group("layout");
    group.throughput(Throughput::Elements(texts.len() as u64));
    for max_width in [None, Some(6.0)] {
        let name = match max_width {
            Some(_) => "300 point labels, 6 em lines",
            None => "300 point labels, one line",
        };
        let options = PointLayoutOptions { max_width_em: max_width, ..Default::default() };
        group.bench_function(name, |b| {
            let mut shaper = Shaper::new();
            let mut layout = TextLayout::new();
            b.iter(|| {
                for text in &texts {
                    shaper.layout_point_into(&fonts.library, text, &stack, &options, &mut layout);
                    black_box(&layout);
                }
            });
        });
    }
    group.bench_function("300 line labels", |b| {
        let mut shaper = Shaper::new();
        let mut label = LineLabelShape::new();
        b.iter(|| {
            for text in &texts {
                shaper.shape_line_label_into(&fonts.library, text, &stack, &ShapeOptions::default(), &mut label);
                black_box(&label);
            }
        });
    });
    group.finish();
}

fn atlas(c: &mut Criterion) {
    let fonts = fonts();
    let mut rasterizer = GlyphRasterizer::new();
    let bitmaps: Vec<_> = (1..fonts.library.glyph_count(fonts.noto).unwrap())
        .take(1000)
        .map(|glyph| {
            (GlyphKey::new(fonts.noto, glyph), rasterizer.rasterize(&fonts.library, fonts.noto, glyph).unwrap())
        })
        .collect();
    let mut group = c.benchmark_group("atlas");
    group.throughput(Throughput::Elements(bitmaps.len() as u64));
    group.bench_function("insert 1000 glyphs", |b| {
        b.iter(|| {
            let mut atlas = GlyphAtlas::new(AtlasConfig { max_pages: 8, ..Default::default() });
            for (key, bitmap) in &bitmaps {
                black_box(atlas.insert(*key, bitmap).unwrap());
            }
            black_box(atlas.take_uploads());
        });
    });
    group.bench_function("insert 1000 glyphs with eviction", |b| {
        // One 512² page holds a few hundred glyphs: most inserts evict.
        b.iter(|| {
            let mut atlas = GlyphAtlas::new(AtlasConfig { page_size: 512, max_pages: 1, padding: 1 });
            for (key, bitmap) in &bitmaps {
                atlas.next_epoch();
                black_box(atlas.insert(*key, bitmap).unwrap());
            }
        });
    });
    group.finish();
}

criterion_group!(benches, shaping, sdf, layout, atlas);
criterion_main!(benches);
