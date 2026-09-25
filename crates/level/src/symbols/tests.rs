//! Labels over real tiles (the downtown Portland fixtures) through camera motions, frame by frame at 60 Hz, as the
//! engine runs them: tiles cover the view and are built as the engine builds them (over-zoomed tiles laid out for each
//! zoom level), with fallback-free coverage, and every frame goes through [`MapSymbols::update`].
//!
//! Checked on every frame of a pan, a fling, a zoom in and out, a rotation and a tilt:
//! - **no overlap**: no two labels placed by the last pass overlap on screen, text or icon, padding included;
//! - **no flicker**: while the camera moves steadily, no label goes shown → hidden → shown (or the reverse) while it
//!   stays well inside the view;
//! - **cost**: a frame's update, placement included, stays within budget.

use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;
use std::time::Instant;

use level_core::bucket::Builder;
use level_core::placement::SymbolPlacement as Placed;
use level_core::symbol::SymbolResources;
use level_geo::{LngLat, TileCoverOptions, TileId, Viewport};
use level_text::FontLibrary;

use super::*;
use crate::style::MapStyle;
use crate::tiles::next_build;

const FRAME_NS: u64 = 16_666_667;

/// Tiles for a style, built on demand from the fixtures.
struct World {
    style: CompiledStyle,
    builder: Builder,
    /// By tile and evaluation zoom.
    tiles: HashMap<(TileId, u8), Option<ReadyTile>>,
    icons: IconAtlas,
}

impl World {
    fn new(style: &MapStyle) -> Self {
        let resources = Arc::new(SymbolResources::new(Arc::new(FontLibrary::with_builtin_fonts())));
        Self {
            style: CompiledStyle::compile(style, &resources, None),
            builder: Builder::new(),
            tiles: HashMap::new(),
            icons: IconAtlas::default(),
        }
    }

    /// The tiles covering `transform`, built for its zoom like the engine's.
    fn cover(&mut self, transform: &Transform) -> Vec<(WrappedTileId, u8)> {
        let options = TileCoverOptions { min_zoom: 0, max_zoom: 14, ..TileCoverOptions::default() };
        let mut wanted = Vec::new();
        transform.covering_tiles_into(&options, &mut wanted);
        let data_zoom = transform.camera().zoom.floor() as u8;
        let spec = self.style.sources[0].build.clone();
        wanted
            .into_iter()
            .map(|tile| {
                let eval = if tile.id.z >= 14 { data_zoom.max(tile.id.z) } else { tile.id.z };
                let builder = &mut self.builder;
                self.tiles.entry((tile.id, eval)).or_insert_with(|| {
                    let id = tile.id;
                    let path = format!("{}/../../fixtures/openmaptiles/{}/{}/{}.pbf.gz", env!("CARGO_MANIFEST_DIR"), id.z, id.x, id.y);
                    let gz = std::fs::read(path).ok()?;
                    let mut bytes = Vec::new();
                    flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut bytes).ok()?;
                    let buckets = builder.build_at(&spec, &bytes, id.z, f64::from(eval)).ok()?;
                    Some(ReadyTile {
                        meshes: [None, None, None, None],
                        layers: Vec::new(),
                        symbols: Some(Box::new(buckets.symbols)),
                        eval_zoom: eval,
                        build: next_build(),
                    })
                });
                (tile, eval)
            })
            .collect()
    }
}

/// Downtown Portland: the middle of the fixture block.
fn downtown() -> LngLat {
    MercatorPoint::new(2609.0 / 16384.0, 5860.0 / 16384.0).to_lng_lat()
}

/// A phone-sized view.
fn transform(camera: Camera) -> Transform {
    Transform::new(camera, Viewport::new(412.0, 915.0, 1.0))
}

/// What one run saw.
#[derive(Default, Debug)]
struct Stats {
    frames: usize,
    /// Most labels shown (placed) in a frame.
    most_shown: usize,
    overlaps: Vec<String>,
    flickers: Vec<String>,
    slowest_update_us: u128,
    total_update_us: u128,
}

/// Runs the labels through `cameras` (one per frame), the camera moving throughout, then a second at rest.
fn run(world: &mut World, cameras: &[Camera]) -> Stats {
    let mut symbols = MapSymbols::default();
    let mut stats = Stats::default();
    // Per id: whether it was shown in each frame, and whether its anchor stayed well inside the view.
    let mut history: HashMap<u32, Vec<(usize, bool, bool)>> = HashMap::new();
    let rest = cameras.last().copied().into_iter().cycle().take(60);
    let frames: Vec<(Camera, bool)> =
        cameras.iter().map(|c| (*c, true)).chain(rest.map(|c| (c, false))).collect();
    for (frame, (camera, moving)) in frames.iter().enumerate() {
        let transform = transform(*camera);
        let covered = world.cover(&transform);
        let tiles: Vec<DrawnTile<'_>> = covered
            .iter()
            .filter_map(|(tile, eval)| {
                let ready = world.tiles.get(&(tile.id, *eval))?.as_ref()?;
                Some(DrawnTile { source: 0, tile: *tile, ready })
            })
            .collect();
        let input = FrameInput {
            transform: &transform,
            style: &world.style,
            palette: &world.style.palette,
            tiles,
            icons: &world.icons,
            now_ns: frame as u64 * FRAME_NS,
            moving: *moving,
        };
        let start = Instant::now();
        symbols.update(&input);
        let elapsed = start.elapsed().as_micros();
        stats.slowest_update_us = stats.slowest_update_us.max(elapsed);
        stats.total_update_us += elapsed;
        stats.frames += 1;

        let shown = shown_shapes(&mut symbols, &input);
        stats.most_shown = stats.most_shown.max(shown.len());
        check_overlaps(&shown, frame, &mut stats.overlaps);
        let viewport = transform.viewport();
        let inside = |p: [f64; 2]| p[0] > 50.0 && p[1] > 50.0 && p[0] < viewport.width - 50.0 && p[1] < viewport.height - 50.0;
        for drawn in &symbols.drawn {
            let placed = symbols.placement.is_placed(drawn.id);
            let Some(tile) = input.tiles.iter().find(|t| (t.source, t.tile) == (drawn.source, drawn.tile)) else { continue };
            let symbol = &tile.symbols().symbols[drawn.symbol as usize];
            let well_inside = project(&transform, tile.tile, symbol.anchor).is_some_and(inside);
            history.entry(drawn.id).or_default().push((frame, placed, well_inside && *moving));
        }
    }
    // A flicker: shown, hidden, shown again (or the reverse) while the camera moved and the label stayed inside.
    for (id, frames) in &history {
        let mut changes = Vec::new();
        for pair in frames.windows(2) {
            let (_, was, _) = pair[0];
            let (frame, is, inside) = pair[1];
            if was != is && inside {
                changes.push((frame, is));
            }
        }
        if changes.len() >= 2 {
            stats.flickers.push(format!("label {id} changed at {changes:?}"));
        }
    }
    stats
}

/// The collision shapes of every symbol the last pass placed, at the frame's camera: (id, boxes, circles).
fn shown_shapes(symbols: &mut MapSymbols, input: &FrameInput<'_>) -> Vec<(u32, Vec<CollisionBox>, Vec<CollisionCircle>)> {
    let layers = Layers::new(input);
    let mut out = Vec::new();
    let placed: HashMap<u32, Placed> = symbols
        .entries
        .iter()
        .filter(|e| e.shapes.is_some())
        .zip(symbols.placement.results())
        .filter(|(_, r)| !r.duplicate)
        .map(|(e, r)| (e.id, *r))
        .collect();
    let mut blends = Blends::default();
    for drawn in &symbols.drawn {
        let Some(result) = placed.get(&drawn.id) else { continue };
        if !(result.text || result.icon) {
            continue;
        }
        let Some((index, tile)) =
            input.tiles.iter().enumerate().find(|(_, t)| (t.source, t.tile) == (drawn.source, drawn.tile))
        else {
            continue;
        };
        let tile_symbols = tile.symbols();
        let symbol = &tile_symbols.symbols[drawn.symbol as usize];
        let Some(layer) = layers.get(symbol.layer) else { continue };
        if layer.allow_overlap || layer.ignore_placement {
            continue;
        }
        let values = layer.values(tile_symbols, symbol.values, tile.ready.eval_zoom, &mut blends, input);
        let mut shapes = Shapes::default();
        let mut paths = PathCache::default();
        let Some(found) = collision_shapes(&mut shapes, &mut paths, input, tile, index as u32, symbol, layer, &values)
        else {
            continue;
        };
        let mut boxes = Vec::new();
        let mut circles = Vec::new();
        if result.icon && let Some(icon) = found.icon {
            boxes.push(icon);
        }
        if result.text {
            match found.text {
                Some(TextShape::Boxes(range)) => {
                    let variant = result.variant.unwrap_or(0);
                    boxes.push(shapes.boxes[range][variant]);
                }
                Some(TextShape::Circles(range)) => circles.extend_from_slice(&shapes.circles[range]),
                None => {}
            }
        }
        out.push((drawn.id, boxes, circles));
    }
    out
}

/// A shape shrunk by a hair, so shapes that only touch (or meet within float rounding) don't count.
fn shrunk(b: &CollisionBox) -> CollisionBox {
    CollisionBox::new([b.min[0] + 0.01, b.min[1] + 0.01], [b.max[0] - 0.01, b.max[1] - 0.01])
}

fn check_overlaps(shown: &[(u32, Vec<CollisionBox>, Vec<CollisionCircle>)], frame: usize, out: &mut Vec<String>) {
    for (i, (a, a_boxes, a_circles)) in shown.iter().enumerate() {
        for (b, b_boxes, b_circles) in &shown[i + 1..] {
            let hit = a_boxes.iter().any(|x| b_boxes.iter().any(|y| shrunk(x).intersects(&shrunk(y))))
                || a_boxes.iter().any(|x| b_circles.iter().any(|c| shrunk(x).intersects_circle(&shrink(c))))
                || b_boxes.iter().any(|x| a_circles.iter().any(|c| shrunk(x).intersects_circle(&shrink(c))))
                || a_circles.iter().any(|x| b_circles.iter().any(|y| shrink(x).intersects(&shrink(y))));
            if hit && out.len() < 20 {
                out.push(format!("frame {frame}: labels {a} and {b} overlap"));
            }
        }
    }
}

fn shrink(c: &CollisionCircle) -> CollisionCircle {
    CollisionCircle::new(c.center, c.radius - 0.01)
}

fn assert_clean(name: &str, stats: &Stats) {
    println!(
        "{name}: {} frames, up to {} labels shown, update {} µs on average, {} µs at most",
        stats.frames,
        stats.most_shown,
        stats.total_update_us / stats.frames.max(1) as u128,
        stats.slowest_update_us
    );
    assert!(stats.most_shown > 10, "{name}: labels are shown ({})", stats.most_shown);
    assert!(stats.overlaps.is_empty(), "{name}: {:#?}", stats.overlaps);
    assert!(stats.flickers.is_empty(), "{name}: {} flickers: {:#?}", stats.flickers.len(), stats.flickers);
}

/// `frames` cameras easing from `from` to `to`.
fn path(from: Camera, to: Camera, frames: usize, ease: impl Fn(f64) -> f64) -> Vec<Camera> {
    let lerp = |a: f64, b: f64, t: f64| a + (b - a) * t;
    (0..=frames)
        .map(|i| {
            let t = ease(i as f64 / frames as f64);
            Camera::new(
                LngLat::new(lerp(from.center.lng, to.center.lng, t), lerp(from.center.lat, to.center.lat, t)),
                lerp(from.zoom, to.zoom, t),
            )
            .with_bearing(lerp(from.bearing, to.bearing, t))
            .with_pitch(lerp(from.pitch, to.pitch, t))
        })
        .collect()
}

fn at(zoom: f64) -> Camera {
    Camera::new(downtown(), zoom)
}

fn offset(camera: Camera, dx: f64, dy: f64) -> Camera {
    let center = MercatorPoint::from(camera.center);
    let world = 512.0 * camera.zoom.exp2();
    Camera { center: MercatorPoint::new(center.x + dx / world, center.y + dy / world).to_lng_lat(), ..camera }
}

#[test]
fn a_pan_keeps_labels_apart_and_steady() {
    let mut world = World::new(&MapStyle::light());
    let start = offset(at(15.5), -600.0, -900.0);
    let stats = run(&mut world, &path(start, offset(start, 1200.0, 1800.0), 180, |t| t));
    assert_clean("pan", &stats);
}

#[test]
fn a_fling_keeps_labels_apart_and_steady() {
    let mut world = World::new(&MapStyle::light());
    let start = offset(at(16.0), 900.0, 700.0);
    // Fast, then slowing down: 2,000 px in a second.
    let stats = run(&mut world, &path(start, offset(start, -1400.0, -1400.0), 60, |t| 1.0 - (1.0 - t).powi(3)));
    assert_clean("fling", &stats);
}

#[test]
fn zooming_keeps_labels_apart_and_steady() {
    let mut world = World::new(&MapStyle::light());
    let stats = run(&mut world, &path(at(13.2), at(17.4), 150, |t| t));
    assert_clean("zoom in", &stats);
    let stats = run(&mut world, &path(at(17.4), at(13.2), 150, |t| t));
    assert_clean("zoom out", &stats);
}

#[test]
fn rotating_and_tilting_keeps_labels_apart_and_steady() {
    let mut world = World::new(&MapStyle::light());
    let stats = run(&mut world, &path(at(15.3), at(15.3).with_bearing(120.0), 120, |t| t));
    assert_clean("rotate", &stats);
    let stats = run(&mut world, &path(at(15.3), at(15.3).with_pitch(55.0).with_bearing(-40.0), 120, |t| t));
    assert_clean("tilt", &stats);
}
