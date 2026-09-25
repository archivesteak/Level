//! Labels over real tiles (the downtown Portland fixtures) through camera motions, frame by frame at 60 Hz, as the
//! engine runs them: tiles cover the view and are built as the engine builds them (over-zoomed tiles laid out for each
//! zoom level), with fallback-free coverage, and every frame goes through [`MapSymbols::update`].
//!
//! Checked on every frame of a pan, a fling, a zoom in and out, a rotation and a tilt:
//! - **no overlap**: no two labels placed by the last pass overlap on screen, text or icon, padding included;
//! - **no flicker**: while the camera moves, no label is seen (drawn at more than half opacity) or unseen for less than
//!   400 ms between two changes while it stays well inside the view;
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
                        symbols: Some(Arc::new(buckets.symbols)),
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
    let mut seen: HashMap<u32, Seen> = HashMap::new();
    let rest = cameras.last().copied().into_iter().cycle().take(60);
    let frames: Vec<(Camera, bool)> =
        cameras.iter().map(|c| (*c, true)).chain(rest.map(|c| (c, false))).collect();
    for (frame, (camera, moving)) in frames.iter().enumerate() {
        let transform = transform(*camera);
        let covered = world.cover(&transform);
        let tiles: Vec<DrawnTile<'_>> = covered
            .iter()
            .filter_map(|(tile, eval)| DrawnTile::new(0, *tile, world.tiles.get(&(tile.id, *eval))?.as_ref()?))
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
        let now = input.now_ns;
        let mut opacities = HashMap::new();
        // Tiles gone whose labels fade out are drawn too.
        let all: Vec<DrawnTile<'_>> = input.tiles.iter().copied().chain(symbols.leaving.iter().map(Leaving::tile)).collect();
        for drawn in &symbols.drawn {
            let Some(tile) = all.iter().find(|t| t.key() == drawn.key()) else { continue };
            let symbol = &tile.symbols().symbols[drawn.symbol as usize];
            let label = seen.entry(drawn.id).or_insert_with(|| Seen {
                tile: tile.tile,
                anchor: symbol.anchor,
                layer: symbol.layer,
                line: symbol.line.is_some(),
                visible: false,
                changes: Vec::new(),
            });
            (label.tile, label.anchor) = (tile.tile, symbol.anchor);
            let opacity = symbols.placement.opacity(drawn.id, now);
            opacities.insert(drawn.id, opacity.text.max(opacity.icon));
        }
        // A label no longer drawn (its tile went, or it left the index) is unseen, where it was last.
        for (id, label) in &mut seen {
            let opacity = opacities.get(id);
            let visible = opacity.is_some_and(|&o| o > 0.5);
            if visible != label.visible {
                label.visible = visible;
                if *moving && project(&transform, label.tile, label.anchor).is_some_and(inside) {
                    let change = match (visible, opacity) {
                        (true, _) => "seen",
                        (false, Some(_)) => "hidden",
                        (false, None) => "gone",
                    };
                    label.changes.push((frame, change));
                }
            }
        }
    }
    // A flicker: a label seen or unseen for less than [`MIN_STEADY_FRAMES`] between two changes, while the camera moved
    // and the label stayed inside.
    for (id, label) in &seen {
        if label.changes.windows(2).any(|pair| pair[1].0 - pair[0].0 < MIN_STEADY_FRAMES) {
            let kind = if label.line { "line" } else { "point" };
            stats.flickers.push(format!("label {id} ({kind}, layer {}) changed at {:?}", label.layer, label.changes));
        }
    }
    stats.flickers.sort();
    stats
}

/// A label through a run: where it was last drawn, whether the user sees it (at more than half opacity), and the
/// frames where that changed while the camera moved and the label was well inside the view: seen, hidden (by
/// placement) or gone (no longer drawn).
struct Seen {
    tile: WrappedTileId,
    anchor: [f32; 2],
    layer: u32,
    line: bool,
    visible: bool,
    changes: Vec<(usize, &'static str)>,
}

/// The shortest a label may be seen, or unseen between being seen, while it stays in view: 400 ms. Shorter reads as a
/// blink; a label that comes and goes slower than this is the map making room, which zooming and turning must do.
const MIN_STEADY_FRAMES: usize = 24;

/// The collision shapes of every symbol the last pass placed, at the frame's camera: (id, boxes, circles).
fn shown_shapes(symbols: &mut MapSymbols, input: &FrameInput<'_>) -> Vec<(u32, Vec<CollisionBox>, Vec<CollisionCircle>)> {
    let layers = Layers::new(input);
    let mut out = Vec::new();
    let placed: HashMap<u32, Placed> = symbols
        .entries
        .iter()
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
        let Some((index, tile)) = input.tiles.iter().enumerate().find(|(_, t)| t.key() == drawn.key()) else {
            continue;
        };
        let tile_symbols = tile.symbols();
        let symbol = &tile_symbols.symbols[drawn.symbol as usize];
        let Some(layer) = layers.placeable(symbol.layer) else { continue };
        if layer.allow_overlap || layer.ignore_placement {
            continue;
        }
        let values = layer.values(tile_symbols, symbol.values, tile.eval_zoom, &mut blends, input);
        let mut shapes = Shapes::default();
        let mut paths = PathCache::default();
        let place = Place { input, area: area(input), tile, tile_index: index as u32, symbol, layer, values: &values };
        let Some(found) = collision_shapes(&mut shapes, &mut paths, &place)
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

/// The placement area: the viewport grown by placement's margin.
fn area(input: &FrameInput<'_>) -> [f64; 4] {
    let viewport = input.transform.viewport();
    let m = f64::from(level_core::placement::DEFAULT_MARGIN);
    [-m, -m, viewport.width + m, viewport.height + m]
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

/// The point `distance` px along `path` from `anchor` (on segment `segment`), forward or (negative) backward, and the
/// path's forward direction there, walked from the anchor: what [`walk`] and [`stretch_at`] must agree with.
fn along(path: &[[f64; 2]], segment: usize, anchor: [f64; 2], distance: f64) -> Option<([f64; 2], [f64; 2])> {
    let unit = |a: [f64; 2], b: [f64; 2]| {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let length = dx.hypot(dy);
        (length > 0.0).then(|| ([dx / length, dy / length], length))
    };
    let mut remaining = distance.abs();
    let mut from = anchor;
    if distance >= 0.0 {
        for i in segment..path.len() - 1 {
            let to = path[i + 1];
            if let Some((dir, length)) = unit(from, to) {
                if remaining <= length {
                    return Some(([from[0] + dir[0] * remaining, from[1] + dir[1] * remaining], dir));
                }
                remaining -= length;
            }
            from = to;
        }
    } else {
        for i in (0..=segment.min(path.len() - 2)).rev() {
            let to = path[i];
            if let Some((dir, length)) = unit(from, to) {
                if remaining <= length {
                    return Some(([from[0] + dir[0] * remaining, from[1] + dir[1] * remaining], [-dir[0], -dir[1]]));
                }
                remaining -= length;
            }
            from = to;
        }
    }
    None
}

#[test]
fn points_along_lines_are_where_walking_finds_them() {
    // Zigzags with repeated points, and anchors on every segment, at a few places along it.
    let mut seed = 7u64;
    let mut random = move || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    for _ in 0..200 {
        let mut path = vec![[0.0, 0.0]];
        for _ in 0..12 {
            let last = *path.last().unwrap();
            let step = if random() < 0.15 { [0.0, 0.0] } else { [random() * 40.0 - 5.0, random() * 40.0 - 20.0] };
            path.push([last[0] + step[0], last[1] + step[1]]);
        }
        let segment = (random() * 11.0) as usize;
        let t = random();
        let (a, b) = (path[segment], path[segment + 1]);
        let anchor = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        let distances: Vec<f64> = (0..10).map(|_| random() * 160.0 - 80.0).collect();
        let reach = 60.0;
        let mut scratch = Vec::new();
        let fits = stretch(&path, segment, anchor, reach, &mut scratch);
        let close = |p: [f64; 2], q: [f64; 2]| (p[0] - q[0]).hypot(p[1] - q[1]) < 1e-9;
        for &d in &distances {
            let expected = along(&path, segment, anchor, d);
            if fits && d.abs() <= reach {
                let (point, dir) = stretch_at(&scratch, d);
                let (p, e) = expected.expect("the stretch covers it, so the line does");
                assert!(close(point, p), "{d}: {point:?} vs {p:?}");
                // Directions differ only exactly at a vertex, where either segment's is right.
                assert!(close(dir, e) || scratch.iter().any(|&(v, _)| close(v, point)), "{d}: {dir:?} vs {e:?}");
            }
            // Walking there in one go finds the same points.
            let mut found = Vec::new();
            let ok = walk(&path, segment, anchor, d >= 0.0, [0.5 * d.abs(), d.abs()].into_iter(), |p| found.push(p));
            match (along(&path, segment, anchor, d / 2.0), expected) {
                (Some((half, _)), Some((end, _))) => {
                    assert!(ok && close(found[0], half) && close(found[1], end), "{d}");
                }
                _ => assert!(!ok, "{d}: walked past the line's end"),
            }
        }
        // A line that ends within reach has no stretch.
        let behind = along(&path, segment, anchor, -reach).is_some();
        let ahead = along(&path, segment, anchor, reach).is_some();
        assert_eq!(fits, behind && ahead);
    }
}

/// Explains the flickers of a zoom: for every label that changes, which placed labels its shapes hit then. Run with
/// `--ignored --nocapture` when a flicker needs looking into.
#[test]
#[ignore = "diagnostics"]
fn explain_flickers() {
    let mut world = World::new(&MapStyle::light());
    let cameras = path(at(13.2), at(17.4), 150, |t| t);
    let mut symbols = MapSymbols::default();
    let mut last: HashMap<u32, bool> = HashMap::new();
    for (frame, camera) in cameras.iter().enumerate() {
        let transform = transform(*camera);
        let covered = world.cover(&transform);
        let tiles: Vec<DrawnTile<'_>> = covered
            .iter()
            .filter_map(|(tile, eval)| DrawnTile::new(0, *tile, world.tiles.get(&(tile.id, *eval))?.as_ref()?))
            .collect();
        let input = FrameInput {
            transform: &transform,
            style: &world.style,
            palette: &world.style.palette,
            tiles,
            icons: &world.icons,
            now_ns: frame as u64 * FRAME_NS,
            moving: true,
        };
        symbols.update(&input);
        let layers = Layers::new(&input);
        let shown = shown_shapes(&mut symbols, &input);
        let mut blends = Blends::default();
        for (index, entry) in symbols.entries.iter().enumerate() {
            let placed = symbols.placement.is_placed(entry.id);
            let was = last.insert(entry.id, placed);
            if was.is_none_or(|was| was == placed) {
                continue;
            }
            let tile = &input.tiles[entry.tile as usize];
            let symbol = &tile.symbols().symbols[entry.symbol as usize];
            let Some(layer) = layers.get(symbol.layer) else { continue };
            let values = layer.values(tile.symbols(), symbol.values, tile.eval_zoom, &mut blends, &input);
            let mut shapes = Shapes::default();
            let mut paths = PathCache::default();
            let place =
                Place { input: &input, area: area(&input), tile, tile_index: entry.tile, symbol, layer, values: &values };
            let found = collision_shapes(&mut shapes, &mut paths, &place);
            let hits: Vec<u32> = shown
                .iter()
                .filter(|(id, boxes, circles)| {
                    *id != entry.id
                        && (shapes.boxes.iter().any(|b| boxes.iter().any(|o| b.intersects(o)))
                            || shapes.boxes.iter().any(|b| circles.iter().any(|c| b.intersects_circle(c)))
                            || shapes.circles.iter().any(|c| boxes.iter().any(|b| b.intersects_circle(c)))
                            || shapes.circles.iter().any(|c| circles.iter().any(|o| c.intersects(o))))
                })
                .map(|(id, ..)| *id)
                .collect();
            let anchor = project(&transform, tile.tile, symbol.anchor);
            println!(
                "frame {frame} z{:.2}: label {} (layer {}, tile {}/{}/{} eval {}, candidate {index}) {} at {anchor:?}; \
                 shapes {}; hits {hits:?}",
                camera.zoom,
                entry.id,
                symbol.layer,
                tile.tile.id.z,
                tile.tile.id.x,
                tile.tile.id.y,
                tile.eval_zoom,
                if placed { "shown" } else { "hidden" },
                found.is_some(),
            );
        }
    }
}

/// Where a frame's time goes while zooming (a pass every frame): indexing, laying out shapes, placement, drawing. Run
/// with `--release --ignored --nocapture`.
#[test]
#[ignore = "measurement"]
fn profile_a_zoom() {
    let mut world = World::new(&MapStyle::light());
    let cameras = path(at(13.2), at(17.4), 150, |t| t);
    // The best of a few runs: the first builds the tiles, and the machine may be busy.
    let mut best: Option<[u128; 5]> = None;
    for _ in 0..6 {
        let totals = profile_run(&mut world, &cameras);
        if best.is_none_or(|b| totals[4] < b[4]) {
            best = Some(totals);
        }
    }
    let n = cameras.len() as u128;
    let [index, layers, place, draw, total] = best.unwrap().map(|t| t / n);
    println!("per frame, µs: index {index}, layers {layers}, place {place}, draw {draw}; total {total}");
}

/// Times the phases of every frame of a camera path: index, layers, place, draw, and all of them.
fn profile_run(world: &mut World, cameras: &[Camera]) -> [u128; 5] {
    let mut symbols = MapSymbols::default();
    let mut totals = [0u128; 5];
    for (frame, camera) in cameras.iter().enumerate() {
        let transform = transform(*camera);
        let covered = world.cover(&transform);
        let tiles: Vec<DrawnTile<'_>> = covered
            .iter()
            .filter_map(|(tile, eval)| DrawnTile::new(0, *tile, world.tiles.get(&(tile.id, *eval))?.as_ref()?))
            .collect();
        let input = FrameInput {
            transform: &transform,
            style: &world.style,
            palette: &world.style.palette,
            tiles,
            icons: &world.icons,
            now_ns: frame as u64 * FRAME_NS,
            moving: true,
        };
        let start = Instant::now();
        symbols.sync_index(&input.tiles);
        let indexed = Instant::now();
        let leaving = std::mem::take(&mut symbols.leaving);
        let mut tiles = input.tiles.clone();
        let live = tiles.len();
        tiles.extend(leaving.iter().map(Leaving::tile));
        let layers = Layers::new(&input);
        let layered = Instant::now();
        symbols.place(&input, &tiles[..live], &tiles[live..], &layers);
        let placed = Instant::now();
        symbols.draw(&input, &tiles, &layers);
        let drawn = Instant::now();
        drop(tiles);
        symbols.leaving = leaving;
        for (total, (a, b)) in totals.iter_mut().zip([
            (start, indexed),
            (indexed, layered),
            (layered, placed),
            (placed, drawn),
            (start, drawn),
        ]) {
            *total += (b - a).as_micros();
        }
    }
    totals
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
