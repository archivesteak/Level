//! Tessellation of the densest z14 fixture tile (downtown Portland, 14/2608/5860): all polygons (fills), raw earcut
//! on the same polygons as a baseline, and all stroked lines for each join type.
//!
//! Run with `cargo bench -p level-geometry`.

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use level_geometry::{FillBuffers, FillTessellator, LineBuffers, LineCap, LineJoin, LineStyle, LineTessellator};

#[path = "../tests/support/mvt.rs"]
#[allow(dead_code)]
mod mvt;

fn tessellate(c: &mut Criterion) {
    let (path, tile) = mvt::densest_tile();
    let polygon_vertices: usize = tile.polygons.iter().flatten().map(Vec::len).sum();
    let line_vertices: usize = tile.lines.iter().map(Vec::len).sum();
    eprintln!(
        "{}: {} polygon features ({} vertices), {} lines ({} vertices)",
        path.display(),
        tile.polygons.len(),
        polygon_vertices,
        tile.lines.len(),
        line_vertices
    );

    let mut group = c.benchmark_group("tile");

    let mut fill = FillTessellator::new();
    let mut fills = FillBuffers::new();
    group.throughput(Throughput::Elements(polygon_vertices as u64));
    group.bench_function("fills", |b| {
        b.iter(|| {
            fills.clear();
            for rings in &tile.polygons {
                fill.tessellate_multipolygon(rings.iter().map(Vec::as_slice), &mut fills).expect("tessellates");
            }
            black_box(fills.indices.len())
        })
    });
    eprintln!("fills: {} vertices, {} triangles", fills.vertices.len(), fills.indices.len() / 3);

    // Baseline: earcut alone on pre-grouped, pre-converted polygons, as the research prototype measured it. The
    // difference to `fills` is the tessellator's own work (ring checks, duplicate removal, index offsets, winding).
    let flat: Vec<(Vec<[f64; 2]>, Vec<u32>)> = tile
        .polygons
        .iter()
        .flat_map(|rings| polygons(rings))
        .map(|rings| {
            let mut pts = Vec::new();
            let mut holes = Vec::new();
            for (i, r) in rings.iter().enumerate() {
                if i > 0 {
                    holes.push(pts.len() as u32);
                }
                pts.extend(r.iter().map(|p| [f64::from(p[0]), f64::from(p[1])]));
            }
            (pts, holes)
        })
        .collect();
    let mut earcut = earcut::Earcut::<f64>::new();
    let mut triangles = Vec::new();
    group.throughput(Throughput::Elements(polygon_vertices as u64));
    group.bench_function("earcut-f64-baseline", |b| {
        b.iter(|| {
            let mut n = 0;
            for (pts, holes) in &flat {
                earcut.earcut(pts.iter().copied(), holes, &mut triangles);
                n += triangles.len();
            }
            black_box(n)
        })
    });

    let mut line = LineTessellator::new();
    let mut lines = LineBuffers::new();
    group.throughput(Throughput::Elements(line_vertices as u64));
    for (name, style) in [
        ("lines/miter", LineStyle::new(LineJoin::Miter, LineCap::Butt)),
        ("lines/bevel", LineStyle::new(LineJoin::Bevel, LineCap::Butt)),
        ("lines/round", LineStyle::new(LineJoin::Round, LineCap::Round)),
    ] {
        group.bench_function(name, |b| {
            b.iter(|| {
                lines.clear();
                for points in &tile.lines {
                    line.tessellate(points, false, &style, &mut lines);
                }
                black_box(lines.indices.len())
            })
        });
        eprintln!("{name}: {} vertices, {} triangles", lines.vertices.len(), lines.indices.len() / 3);
    }

    group.finish();
}

/// Groups an MVT feature's rings into polygons: exterior (positive area) followed by its holes (negative area).
fn polygons(rings: &[Vec<[i32; 2]>]) -> Vec<Vec<&[[i32; 2]]>> {
    let mut out: Vec<Vec<&[[i32; 2]]>> = Vec::new();
    for r in rings {
        let a = level_geometry::ring_area2(r);
        if a > 0 {
            out.push(vec![r]);
        } else if a < 0
            && let Some(p) = out.last_mut()
        {
            p.push(r);
        }
    }
    out
}

criterion_group!(benches, tessellate);
criterion_main!(benches);
