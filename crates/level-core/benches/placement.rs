//! Placement benchmarks. docs/PLAN.md §6 budgets a placement pass at ≤ 1 ms on the Pixel 9 (§2 measured the collision
//! grid at 0.2 ms for 4,500 candidates on desktop). The scene is a dense downtown on a phone-sized viewport (412 × 915
//! dp): 4,500 candidates from the tiles around it, clustered on the centre, of four kinds: POIs (an icon and text,
//! a third of them with four variable anchors, half with optional text), house numbers, area and place names
//! (one or two lines), and street names along the roads (5–15 circles each).
//!
//! Also [`CrossTileIndex::add_tile`] for a dense tile (500 labels): into an empty index, below an indexed parent
//! (zooming in), and rebuilding the same tile.

use std::hint::black_box;
use std::time::{Duration, Instant};

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use level_core::placement::{
    Candidate, CollisionBox, CollisionCircle, CrossTileIndex, DEFAULT_CELL_SIZE, Placement, Shape, TileSymbol,
};
use level_geo::{TileId, WrappedTileId};

const VIEW: [f32; 2] = [412.0, 915.0];
const CANDIDATES: usize = 4_500;
const PASS_NS: u64 = 100_000_000;

/// A deterministic generator.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // SplitMix64.
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit() as f32
    }

    fn normal(&mut self) -> f32 {
        // Box–Muller.
        let (u, v) = (self.unit().max(1e-12), self.unit());
        ((-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()) as f32
    }
}

/// A symbol that owns its shapes.
struct Sym {
    id: u32,
    /// Style layer: the first key of the priority order.
    layer: u32,
    text: Option<Text>,
    icon: Option<CollisionBox>,
    optional: bool,
}

enum Text {
    Boxes(Vec<CollisionBox>),
    Circles(Vec<CollisionCircle>),
}

impl Sym {
    fn candidate(&self) -> Candidate<'_> {
        Candidate {
            id: self.id,
            text: self.text.as_ref().map(|t| match t {
                Text::Boxes(b) => Shape::Boxes(b),
                Text::Circles(c) => Shape::Circles(c),
            }),
            icon: self.icon,
            allow_overlap: false,
            ignore_placement: false,
            optional: self.optional,
            obstacle: false,
        }
    }

    fn translated(&self, d: [f32; 2]) -> Sym {
        Sym {
            id: self.id,
            layer: self.layer,
            text: self.text.as_ref().map(|t| match t {
                Text::Boxes(b) => Text::Boxes(b.iter().map(|b| b.translated(d)).collect()),
                Text::Circles(c) => Text::Circles(c.iter().map(|c| c.translated(d)).collect()),
            }),
            icon: self.icon.map(|b| b.translated(d)),
            optional: self.optional,
        }
    }
}

/// The downtown scene: 60 % of anchors clustered on the centre (σ = 180 px), the rest spread over the tiles around
/// the viewport (300 px beyond it on every side).
fn downtown(seed: u64) -> Vec<Sym> {
    let mut rng = Rng(seed);
    let centre = [VIEW[0] / 2.0, VIEW[1] / 2.0];
    (0..CANDIDATES as u32)
        .map(|i| {
            let (x, y) = if rng.unit() < 0.6 {
                (centre[0] + 180.0 * rng.normal(), centre[1] + 180.0 * rng.normal())
            } else {
                (rng.range(-300.0, VIEW[0] + 300.0), rng.range(-300.0, VIEW[1] + 300.0))
            };
            let kind = rng.unit();
            let mut sym = Sym { id: i + 1, layer: 0, text: None, icon: None, optional: false };
            if kind < 0.35 {
                // POI: an 18-px icon, text beside it.
                let (w, h) = (rng.range(40.0, 140.0), 16.0);
                sym.layer = 4;
                sym.icon = Some(CollisionBox::centered([x, y], [18.0, 18.0]));
                sym.optional = rng.unit() < 0.5;
                let below = CollisionBox::new([x - w / 2.0, y + 11.0], [x + w / 2.0, y + 11.0 + h]);
                sym.text = Some(Text::Boxes(if rng.unit() < 0.33 {
                    vec![
                        CollisionBox::new([x + 11.0, y - h / 2.0], [x + 11.0 + w, y + h / 2.0]),
                        CollisionBox::new([x - 11.0 - w, y - h / 2.0], [x - 11.0, y + h / 2.0]),
                        below,
                        CollisionBox::new([x - w / 2.0, y - 11.0 - h], [x + w / 2.0, y - 11.0]),
                    ]
                } else {
                    vec![below]
                }));
            } else if kind < 0.60 {
                // House number.
                sym.layer = 5;
                let size = [rng.range(18.0, 36.0), 13.0];
                sym.text = Some(Text::Boxes(vec![CollisionBox::centered([x, y], size)]));
            } else if kind < 0.80 {
                // Street name: circles along a gently bending road, one per ~14 px.
                sym.layer = 2;
                let count = 5 + (rng.next() % 11) as usize;
                let r = rng.range(7.0, 8.0);
                let mut angle = rng.range(0.0, std::f32::consts::PI);
                let bend = rng.range(-0.05, 0.05);
                let (mut px, mut py) = (x, y);
                let circles = (0..count)
                    .map(|_| {
                        let c = CollisionCircle::new([px, py], r);
                        px += angle.cos() * 1.8 * r;
                        py += angle.sin() * 1.8 * r;
                        angle += bend;
                        c
                    })
                    .collect();
                sym.text = Some(Text::Circles(circles));
            } else {
                // Area or place name, one or two lines.
                sym.layer = 3;
                let lines = if rng.unit() < 0.4 { 2.0 } else { 1.0 };
                let size = [rng.range(60.0, 200.0), 18.0 * lines];
                sym.text = Some(Text::Boxes(vec![CollisionBox::centered([x, y], size)]));
            }
            sym
        })
        .collect()
}

/// The priority contract's order: layer (street names first, house numbers last), longest placed first, id.
fn sorted<'s>(syms: &'s [Sym], placement: &Placement) -> Vec<Candidate<'s>> {
    let mut order: Vec<&Sym> = syms.iter().collect();
    order.sort_by_key(|s| (s.layer, placement.placed_since(s.id).unwrap_or(u64::MAX), s.id));
    order.iter().map(|s| s.candidate()).collect()
}

fn placement(c: &mut Criterion) {
    let syms = downtown(1);
    let mut warm = Placement::new();
    warm.place(&sorted(&syms, &warm), VIEW, 0);
    let list = sorted(&syms, &warm);
    warm.place(&list, VIEW, PASS_NS);
    let placed = warm.results().iter().filter(|r| r.text || r.icon).count();
    let texts = warm.results().iter().filter(|r| r.text).count();
    eprintln!("downtown: {placed} of {CANDIDATES} symbols placed ({texts} with text)");

    c.bench_function("placement: 4,500 downtown candidates, first pass", |b| {
        b.iter_batched(
            Placement::new,
            |mut p| {
                p.place(black_box(&list), VIEW, 0);
                p
            },
            BatchSize::SmallInput,
        );
    });
    // The default cell size, then others for comparison (see the grid's docs).
    let others = [16.0, 32.0, 48.0, 64.0, 96.0].into_iter().filter(|&cell| cell != DEFAULT_CELL_SIZE);
    for cell in std::iter::once(DEFAULT_CELL_SIZE).chain(others) {
        let mut p = warm.clone();
        p.set_cell_size(cell);
        let mut now = 2 * PASS_NS;
        c.bench_function(&format!("placement: 4,500 downtown candidates, steady pass, {cell} px cells"), |b| {
            b.iter(|| {
                now += PASS_NS;
                p.place(black_box(&list), VIEW, now);
            });
        });
    }

    // Where the time goes: the same pass with every candidate beyond the margin, so no collision work at all.
    let far: Vec<Sym> = syms.iter().map(|s| s.translated([10_000.0, 0.0])).collect();
    let far_list = sorted(&far, &warm);
    let mut p = warm.clone();
    let mut now = 2 * PASS_NS;
    c.bench_function("placement: 4,500 candidates beyond the margin (no collision work)", |b| {
        b.iter(|| {
            now += PASS_NS;
            p.place(black_box(&far_list), VIEW, now);
        });
    });

    // Panning: 16 frames 3 px apart, played back and forth; each pass sorted by the state the previous one left
    // (the sort isn't timed).
    let frames: Vec<Vec<Sym>> =
        (0..16).map(|k| syms.iter().map(|s| s.translated([-3.0 * k as f32, 0.0])).collect()).collect();
    let mut p = warm.clone();
    c.bench_function("placement: 4,500 downtown candidates, panning", |b| {
        b.iter_custom(|iterations| {
            let mut total = Duration::ZERO;
            let mut now = 10 * PASS_NS;
            for i in 0..iterations {
                let k = (i % 30) as usize;
                let list = sorted(&frames[if k < 16 { k } else { 30 - k }], &p);
                now += PASS_NS;
                let start = Instant::now();
                p.place(black_box(&list), VIEW, now);
                total += start.elapsed();
            }
            total
        });
    });
}

/// A dense z14 tile: 500 labels, keyed by ~300 distinct names (streets repeat), over 6 layers.
fn dense_tile(tile: WrappedTileId, seed: u64) -> Vec<TileSymbol> {
    let mut rng = Rng(seed);
    let (nw, _) = tile.id.mercator_bounds();
    let size = tile.id.mercator_size();
    (0..500)
        .map(|_| TileSymbol {
            layer: (rng.next() % 6) as u32,
            key: rng.next() % 300,
            anchor: [nw.x + size * rng.unit(), nw.y + size * rng.unit()],
        })
        .collect()
}

fn cross_tile(c: &mut Criterion) {
    let parent = WrappedTileId::new(0, TileId::new(14, 2608, 5860).unwrap());
    let child = parent.children().unwrap()[0];
    let parent_labels = dense_tile(parent, 7);
    // The child: the parent's labels in its quarter (moved by up to 2 px at z14) and new ones up to 500.
    let (nw, se) = child.id.mercator_bounds();
    let px = 1.0 / (512.0 * 16_384.0);
    let mut rng = Rng(8);
    let mut child_labels: Vec<TileSymbol> = parent_labels
        .iter()
        .filter(|s| (nw.x..se.x).contains(&s.anchor[0]) && (nw.y..se.y).contains(&s.anchor[1]))
        .map(|s| TileSymbol {
            anchor: [
                s.anchor[0] + px * f64::from(rng.range(-2.0, 2.0)),
                s.anchor[1] + px * f64::from(rng.range(-2.0, 2.0)),
            ],
            ..*s
        })
        .collect();
    let shared = child_labels.len();
    child_labels.extend(dense_tile(child, 9).into_iter().take(500 - shared));
    eprintln!("cross-tile: the child shares {shared} of its 500 labels with its parent");

    c.bench_function("cross-tile: add a 500-label tile to an empty index", |b| {
        b.iter_batched(
            CrossTileIndex::new,
            |mut index| {
                index.add_tile(0, parent, black_box(&parent_labels));
                index
            },
            BatchSize::SmallInput,
        );
    });
    let mut with_parent = CrossTileIndex::new();
    with_parent.add_tile(0, parent, &parent_labels);
    c.bench_function("cross-tile: add a 500-label child below its indexed parent", |b| {
        b.iter_batched(
            || with_parent.clone(),
            |mut index| {
                index.add_tile(0, child, black_box(&child_labels));
                index
            },
            BatchSize::SmallInput,
        );
    });
    let mut rebuilt = with_parent.clone();
    c.bench_function("cross-tile: rebuild a 500-label tile", |b| {
        b.iter(|| black_box(rebuilt.add_tile(0, parent, black_box(&parent_labels)).len()));
    });
}

criterion_group! {
    name = benches;
    config = Criterion::default().sample_size(50);
    targets = placement, cross_tile
}
criterion_main!(benches);
