//! Labels and icons on screen: the runtime side of symbol layers (docs/PLAN.md §4.6).
//!
//! Tiles arrive with their symbols laid out on a worker ([`TileSymbols`]): anchors in tile units, text in em with its
//! glyphs in the atlas, icons by id. Each frame, per map, [`MapSymbols::update`]:
//!
//! 1. **Indexes** the drawn tiles' symbols: tiles that start or stop being drawn (or are rebuilt) are added to or
//!    removed from the [`CrossTileIndex`], which gives each label an id that survives zooming, fallbacks and
//!    rebuilds, so its state carries over and nothing re-fades.
//! 2. **Places** them when tiles changed, every frame while the view zooms, rotates or tilts (labels move relative to
//!    each other then, and could come to overlap between passes), every 100 ms while it only pans, and once when it
//!    comes to rest: every symbol of every drawn tile is projected to the screen as collision shapes (a box per text variant, circles
//!    along a line label, the icon's box; each with its padding), sorted by priority (topmost layer first, then sort
//!    key, then labels already shown, longest first, then id; a label in several tiles comes from the tile nearest the
//!    view's zoom first) and handed to [`Placement`].
//! 3. **Draws** every placed or fading symbol at the current camera, with its fade opacity: its icon, its text (point
//!    labels at the variant placed, line labels walked glyph by glyph along their projected line and turned to read
//!    left to right, with 10° of hysteresis so they don't flip back and forth), and its text background box.
//!    Quads are batched bottom to top by layer, each layer's icons below its text.
//!
//! Between passes, labels keep their places and follow the camera, so a pan never makes labels jump; they only
//! appear, disappear or change anchors at a pass, fading over 200 ms.
//!
//! Values that vary per feature were sampled when the tile was built (`level_core::symbol`); the rest are evaluated
//! here once per layer and frame, with the frame's palette, so theme switches cross-fade labels too.

use std::collections::HashMap;
use std::f64::consts::{FRAC_PI_2, PI};

use level_core::bucket::EXTENT;
use level_core::placement::{
    Candidate, CollisionBox, CollisionCircle, CrossTileIndex, Placement, Shape, SymbolOpacity, TileSymbol,
};
use level_core::symbol::{SymbolFeatureValues, SymbolIcon, SymbolText, TileSymbols};
use level_geo::{Camera, DVec2, MercatorPoint, Transform, WrappedTileId};
use level_render::{AtlasPage, BoxInstance, QuadBatch, QuadInstance};
use level_style::{
    Color, EvalContext, LayerKind, Palette, PaletteColor, Property, PropertyType, RotationAlignment, SymbolLayer,
    SymbolPlacement,
};
use level_text::{Anchor, IconAtlas, IconEntry, IconKind, SDF_PX_PER_EM};
use rustc_hash::FxHashMap;

use crate::style::{CompiledStyle, DrawKind};
use crate::tiles::ReadyTile;

#[cfg(test)]
mod tests;

/// Placement runs at most this often while the camera pans.
const PLACEMENT_INTERVAL_NS: u64 = 100_000_000;
/// A line label turns over once it points this far past vertical, and back once it's this far on the other side.
const UPRIGHT_HYSTERESIS: f64 = 10.0 * PI / 180.0;
/// Line labels collide as circles this far apart, in radii.
const CIRCLE_SPACING: f64 = 1.0;

/// A tile drawn this frame that has symbols.
#[derive(Clone, Copy)]
pub(crate) struct DrawnTile<'a> {
    /// Its source's index in the style.
    pub source: u32,
    pub tile: WrappedTileId,
    pub ready: &'a ReadyTile,
}

impl DrawnTile<'_> {
    fn symbols(&self) -> &TileSymbols {
        // Only tiles with symbols are drawn tiles (see `MapSymbols::update`).
        self.ready.symbols.as_deref().expect("a drawn tile has symbols")
    }
}

/// What a frame's symbols depend on.
pub(crate) struct FrameInput<'a> {
    pub transform: &'a Transform,
    pub style: &'a CompiledStyle,
    /// The frame's palette (a blend during a theme switch).
    pub palette: &'a Palette,
    /// Every drawn tile, of every source; those without symbols are skipped.
    pub tiles: Vec<DrawnTile<'a>>,
    pub icons: &'a IconAtlas,
    /// The frame's time.
    pub now_ns: u64,
    /// The camera is moving (a gesture, an animation or momentum).
    pub moving: bool,
}

/// An indexed tile: its build and its symbols' cross-tile ids.
struct Indexed {
    build: u64,
    ids: Vec<u32>,
}

/// A symbol placed by the last pass (or fading out from it), drawn every frame until the next pass.
#[derive(Clone, Copy, Debug)]
struct Drawn {
    source: u32,
    tile: WrappedTileId,
    build: u64,
    symbol: u32,
    id: u32,
}

/// When the last pass ran, and what it saw.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pass {
    time_ns: u64,
    camera: Camera,
    size: [f64; 2],
}

/// One map's labels and icons: placement state, and the quads of the last frame.
#[derive(Default)]
pub(crate) struct MapSymbols {
    index: CrossTileIndex,
    placement: Placement,
    indexed: HashMap<(u32, WrappedTileId), Indexed>,
    last_pass: Option<Pass>,
    /// Tiles changed since the last pass.
    stale: bool,
    drawn: Vec<Drawn>,
    /// Line labels drawn turned over (to read left to right), by id.
    flipped: FxHashMap<u32, bool>,
    /// The frame's quads, boxes and batches, for the renderer.
    pub quads: Vec<QuadInstance>,
    pub boxes: Vec<BoxInstance>,
    pub batches: Vec<QuadBatch>,
    /// Scratch.
    entries: Vec<Entry>,
    shapes: Shapes,
    paths: PathCache,
    sorted: Vec<(u64, AtlasPage, QuadInstance)>,
}

impl MapSymbols {
    /// Whether labels are still settling: a pass is due, or labels are fading.
    pub fn is_settling(&self, now_ns: u64) -> bool {
        self.stale || self.placement.is_fading(now_ns)
    }

    /// Forgets every tile and label (a new style).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Indexes, places (when due) and draws the frame's symbols into [`quads`](Self::quads),
    /// [`boxes`](Self::boxes) and [`batches`](Self::batches). Returns whether labels are still fading, so frames
    /// must keep coming.
    pub fn update(&mut self, input: &FrameInput<'_>) -> bool {
        let tiles: Vec<DrawnTile<'_>> =
            input.tiles.iter().copied().filter(|t| t.ready.symbols.as_ref().is_some_and(|s| !s.is_empty())).collect();
        self.sync_index(&tiles);
        let layers = Layers::new(input);
        let viewport = input.transform.viewport();
        let size = [viewport.width, viewport.height];
        let camera = *input.transform.camera();
        let due = match self.last_pass {
            None => true,
            Some(pass) => {
                let moved = pass.camera != camera || pass.size != size;
                // Zooming, rotating, tilting and resizing move labels relative to each other, so two labels could
                // come to overlap between passes: those place every frame (a pass costs well under a millisecond). A
                // flat pan moves everything together, so it places every 100 ms, which is enough to bring in labels
                // from the margin.
                let reshaped = pass.size != size
                    || pass.camera.zoom != camera.zoom
                    || pass.camera.bearing != camera.bearing
                    || pass.camera.pitch != camera.pitch
                    || camera.pitch != 0.0
                    || pass.camera.padding != camera.padding;
                self.stale
                    || (moved && (reshaped || !input.moving))
                    || (moved && input.now_ns.saturating_sub(pass.time_ns) >= PLACEMENT_INTERVAL_NS)
            }
        };
        if due {
            self.place(input, &tiles, &layers);
            self.last_pass = Some(Pass { time_ns: input.now_ns, camera, size });
            self.stale = false;
        }
        self.draw(input, &tiles, &layers);
        self.placement.is_fading(input.now_ns)
    }

    /// Brings the cross-tile index in line with the drawn tiles.
    fn sync_index(&mut self, tiles: &[DrawnTile<'_>]) {
        let drawn: HashMap<(u32, WrappedTileId), u64> = tiles.iter().map(|t| ((t.source, t.tile), t.ready.build)).collect();
        let gone: Vec<(u32, WrappedTileId)> =
            self.indexed.iter().filter(|(key, indexed)| drawn.get(key) != Some(&indexed.build)).map(|(k, _)| *k).collect();
        for key in gone {
            if !drawn.contains_key(&key) {
                self.index.remove_tile(key.0, key.1);
            }
            self.indexed.remove(&key);
            self.stale = true;
        }
        for tile in tiles {
            let key = (tile.source, tile.tile);
            if self.indexed.contains_key(&key) {
                continue;
            }
            let symbols = tile.symbols();
            let size = tile.tile.id.mercator_size();
            let (x0, y0) = (f64::from(tile.tile.id.x) * size, f64::from(tile.tile.id.y) * size);
            let unit = size / f64::from(EXTENT);
            let entries: Vec<TileSymbol> = symbols
                .symbols
                .iter()
                .map(|s| TileSymbol {
                    layer: s.layer,
                    key: s.key,
                    anchor: [x0 + f64::from(s.anchor[0]) * unit, y0 + f64::from(s.anchor[1]) * unit],
                })
                .collect();
            let ids = self.index.add_tile(tile.source, tile.tile, &entries).to_vec();
            self.indexed.insert(key, Indexed { build: tile.ready.build, ids });
            self.stale = true;
        }
    }

    /// A placement pass over every symbol of every drawn tile.
    fn place(&mut self, input: &FrameInput<'_>, tiles: &[DrawnTile<'_>], layers: &Layers<'_>) {
        let transform = input.transform;
        let ideal_zoom = transform.camera().zoom.floor();
        self.entries.clear();
        for (tile_index, tile) in tiles.iter().enumerate() {
            let Some(indexed) = self.indexed.get(&(tile.source, tile.tile)) else { continue };
            let distance = (f64::from(tile.tile.id.z) - ideal_zoom).abs() as u8;
            for (symbol_index, symbol) in tile.symbols().symbols.iter().enumerate() {
                if layers.get(symbol.layer).is_none() {
                    continue;
                }
                let id = indexed.ids[symbol_index];
                self.entries.push(Entry {
                    layer: symbol.layer,
                    sort_key: symbol.sort_key,
                    placed_since: self.placement.placed_since(id).unwrap_or(u64::MAX),
                    id,
                    zoom_distance: distance,
                    tile: tile_index as u32,
                    symbol: symbol_index as u32,
                    shapes: None,
                });
            }
        }
        // Topmost layer first, then sort key, labels shown longest, id; the same label from the tile nearest the view's
        // zoom first.
        self.entries.sort_by(|a, b| {
            b.layer
                .cmp(&a.layer)
                .then(a.sort_key.total_cmp(&b.sort_key))
                .then(a.placed_since.cmp(&b.placed_since))
                .then(a.id.cmp(&b.id))
                .then(a.zoom_distance.cmp(&b.zoom_distance))
        });

        self.shapes.clear();
        self.paths.clear();
        let mut blends = Blends::default();
        for entry in &mut self.entries {
            let tile = &tiles[entry.tile as usize];
            let symbols = tile.symbols();
            let symbol = &symbols.symbols[entry.symbol as usize];
            let Some(layer) = layers.get(symbol.layer) else { continue };
            let values = layer.values(symbols, symbol.values, tile.ready.eval_zoom, &mut blends, input);
            entry.shapes =
                collision_shapes(&mut self.shapes, &mut self.paths, input, tile, entry.tile, symbol, layer, &values);
        }
        let candidates: Vec<Candidate<'_>> = self
            .entries
            .iter()
            .filter_map(|entry| {
                let shapes = entry.shapes.as_ref()?;
                let layer = layers.get(tiles[entry.tile as usize].symbols().symbols[entry.symbol as usize].layer)?;
                let text = shapes.text.as_ref().map(|text| match text {
                    TextShape::Boxes(range) => Shape::Boxes(&self.shapes.boxes[range.clone()]),
                    TextShape::Circles(range) => Shape::Circles(&self.shapes.circles[range.clone()]),
                });
                Some(Candidate {
                    id: entry.id,
                    text,
                    icon: shapes.icon,
                    allow_overlap: layer.allow_overlap,
                    ignore_placement: layer.ignore_placement,
                    optional: layer.optional,
                })
            })
            .collect();
        let viewport = transform.viewport();
        self.placement.place(&candidates, [viewport.width as f32, viewport.height as f32], input.now_ns);
        let results = self.placement.results();
        self.drawn.clear();
        let placed = self.entries.iter().filter(|e| e.shapes.is_some());
        for (entry, result) in placed.zip(results) {
            if result.duplicate {
                continue;
            }
            let tile = &tiles[entry.tile as usize];
            self.drawn.push(Drawn {
                source: tile.source,
                tile: tile.tile,
                build: tile.ready.build,
                symbol: entry.symbol,
                id: entry.id,
            });
        }
    }

    /// The frame's quads: every symbol the last pass placed or is fading out, at the current camera.
    fn draw(&mut self, input: &FrameInput<'_>, tiles: &[DrawnTile<'_>], layers: &Layers<'_>) {
        self.quads.clear();
        self.boxes.clear();
        self.batches.clear();
        self.sorted.clear();
        self.paths.clear();
        let by_key: HashMap<(u32, WrappedTileId), usize> =
            tiles.iter().enumerate().map(|(i, t)| ((t.source, t.tile), i)).collect();
        let mut blends = Blends::default();
        let mut seen_flips: FxHashMap<u32, bool> = FxHashMap::default();
        for drawn in &self.drawn {
            let Some(&tile_index) = by_key.get(&(drawn.source, drawn.tile)) else { continue };
            let tile = &tiles[tile_index];
            if tile.ready.build != drawn.build {
                continue;
            }
            let opacity = self.placement.opacity(drawn.id, input.now_ns);
            if opacity.is_hidden() {
                continue;
            }
            let symbols = tile.symbols();
            let Some(symbol) = symbols.symbols.get(drawn.symbol as usize) else { continue };
            let Some(layer) = layers.get(symbol.layer) else { continue };
            let values = layer.values(symbols, symbol.values, tile.ready.eval_zoom, &mut blends, input);
            let Some(anchor) = project(input.transform, tile.tile, symbol.anchor) else { continue };
            let order = u64::from(symbol.layer) << 1;
            let mut out = Output { sorted: &mut self.sorted, boxes: &mut self.boxes };
            let line = symbol.line.as_ref().and_then(|line| {
                let path = self.paths.project(input.transform, tile_index as u32, tile, line.path.clone())?;
                Some((path, line.segment as usize))
            });
            // The angle the symbol's text and icon turn with the map, when they're map-aligned.
            let base_angle = match (&line, layer.map_aligned) {
                (Some((path, segment)), true) => segment_angle(path, *segment),
                (None, true) => -input.transform.camera().bearing.to_radians(),
                _ => 0.0,
            };
            if let Some(icon) = &symbol.icon
                && opacity.icon > 0.0
                && let Some(entry) = input.icons.get(icon.id)
            {
                draw_icon(&mut out, order, anchor, base_angle, icon, &entry, &values, opacity);
            }
            if opacity.text > 0.0 {
                match &symbol.text {
                    Some(SymbolText::Point { variants }) => {
                        let variant = self.placement.variant(drawn.id).unwrap_or(0);
                        let count = (variants.end - variants.start) as usize;
                        let variant = &symbols.variants[variants.start as usize + variant.min(count.saturating_sub(1))];
                        let glyphs = &symbols.glyphs[variant.glyphs.start as usize..variant.glyphs.end as usize];
                        let size = f64::from(values.text_size);
                        let bounds = variant.bounds_em.map(|v| f64::from(v) * size);
                        draw_straight_text(
                            &mut out,
                            order | 1,
                            anchor,
                            base_angle,
                            symbol.slant,
                            glyphs,
                            bounds,
                            &values,
                            opacity,
                        );
                    }
                    Some(SymbolText::Line { glyphs, width_em }) if !layer.map_aligned => {
                        let bounds = straight_bounds(*width_em, f64::from(values.text_size));
                        let glyphs = &symbols.glyphs[glyphs.start as usize..glyphs.end as usize];
                        draw_straight_text(&mut out, order | 1, anchor, 0.0, symbol.slant, glyphs, bounds, &values, opacity);
                    }
                    Some(SymbolText::Line { glyphs, width_em }) => {
                        if let Some((path, segment)) = &line {
                            let flipped = self.flipped.get(&drawn.id).copied().unwrap_or(false);
                            let text = LineText { path, segment: *segment, anchor, width_em: *width_em };
                            if let Some(now) = draw_line_text(
                                &mut out,
                                order | 1,
                                &text,
                                flipped,
                                symbol.slant,
                                &symbols.glyphs[glyphs.start as usize..glyphs.end as usize],
                                &values,
                                opacity,
                            ) {
                                seen_flips.insert(drawn.id, now);
                            }
                        }
                    }
                    None => {}
                }
            }
        }
        self.flipped = seen_flips;
        // Bottom to top by layer, icons below text; within that, by page, keeping the order.
        self.sorted.sort_by_key(|(order, page, _)| (*order, page_rank(*page)));
        for (_, page, quad) in self.sorted.drain(..) {
            let index = self.quads.len() as u32;
            match self.batches.last_mut() {
                Some(batch) if batch.atlas == page && batch.instances.end == index => batch.instances.end += 1,
                _ => self.batches.push(QuadBatch { atlas: page, instances: index..index + 1 }),
            }
            self.quads.push(quad);
        }
    }
}

/// Sorts pages: glyph pages, then SDF icon pages, then colour icon pages, each by index.
fn page_rank(page: AtlasPage) -> (u8, u16) {
    match page {
        AtlasPage::Glyph(n) => (0, n),
        AtlasPage::SdfIcon(n) => (1, n),
        AtlasPage::ColorIcon(n) => (2, n),
    }
}

/// A symbol in a placement pass.
struct Entry {
    layer: u32,
    sort_key: f32,
    placed_since: u64,
    id: u32,
    zoom_distance: u8,
    tile: u32,
    symbol: u32,
    /// Its collision shapes, once projected; `None` when it can't be shown (behind the camera, off its line).
    shapes: Option<EntryShapes>,
}

struct EntryShapes {
    text: Option<TextShape>,
    icon: Option<CollisionBox>,
}

enum TextShape {
    Boxes(std::ops::Range<usize>),
    Circles(std::ops::Range<usize>),
}

/// The collision shapes of a pass.
#[derive(Default)]
struct Shapes {
    boxes: Vec<CollisionBox>,
    circles: Vec<CollisionCircle>,
}

impl Shapes {
    fn clear(&mut self) {
        self.boxes.clear();
        self.circles.clear();
    }
}

/// Line label paths projected to the screen, each once per pass or frame.
#[derive(Default)]
struct PathCache {
    points: Vec<[f64; 2]>,
    /// By (tile, first point): where its projection is in `points`, or `None` when part of it is behind the camera.
    ranges: FxHashMap<(u32, u32), Option<std::ops::Range<usize>>>,
}

impl PathCache {
    fn clear(&mut self) {
        self.points.clear();
        self.ranges.clear();
    }

    fn project(
        &mut self,
        transform: &Transform,
        tile_index: u32,
        tile: &DrawnTile<'_>,
        path: std::ops::Range<u32>,
    ) -> Option<&[[f64; 2]]> {
        let range = self.ranges.entry((tile_index, path.start)).or_insert_with(|| {
            let start = self.points.len();
            for point in &tile.symbols().paths[path.start as usize..path.end as usize] {
                match project(transform, tile.tile, *point) {
                    Some(p) => self.points.push(p),
                    None => {
                        self.points.truncate(start);
                        return None;
                    }
                }
            }
            Some(start..self.points.len())
        });
        range.clone().map(|range| &self.points[range])
    }
}

/// A tile-unit point of `tile` on screen (logical px), if it's in front of the camera.
fn project(transform: &Transform, tile: WrappedTileId, point: [f32; 2]) -> Option<[f64; 2]> {
    let unit = tile.id.mercator_size() / f64::from(EXTENT);
    let origin = tile.mercator_origin();
    let mercator = MercatorPoint::new(origin.x + f64::from(point[0]) * unit, origin.y + f64::from(point[1]) * unit);
    transform.mercator_to_screen_checked(mercator).map(|p: DVec2| [p.x, p.y])
}

fn rotate([x, y]: [f64; 2], angle: f64) -> [f64; 2] {
    let (sin, cos) = angle.sin_cos();
    [x * cos - y * sin, x * sin + y * cos]
}

fn add(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] + b[0], a[1] + b[1]]
}

/// The screen box `[min_x, min_y, max_x, max_y]` (relative to the anchor), turned by `angle` around the anchor: its
/// axis-aligned bounds, grown by `padding` on every side, and moved to `anchor`.
fn turned_box(bounds: [f64; 4], angle: f64, padding: f64, anchor: [f64; 2]) -> CollisionBox {
    let corners = [[bounds[0], bounds[1]], [bounds[2], bounds[1]], [bounds[0], bounds[3]], [bounds[2], bounds[3]]];
    let (mut min, mut max) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
    for corner in corners {
        let [x, y] = if angle == 0.0 { corner } else { rotate(corner, angle) };
        min = [min[0].min(x), min[1].min(y)];
        max = [max[0].max(x), max[1].max(y)];
    }
    CollisionBox::new(
        [(anchor[0] + min[0] - padding) as f32, (anchor[1] + min[1] - padding) as f32],
        [(anchor[0] + max[0] + padding) as f32, (anchor[1] + max[1] + padding) as f32],
    )
}

/// Where the centre of a `size` box goes relative to the point its `anchor` part sits on.
fn anchor_shift(anchor: Anchor, [w, h]: [f64; 2]) -> [f64; 2] {
    let x = match anchor {
        Anchor::Left | Anchor::TopLeft | Anchor::BottomLeft => w / 2.0,
        Anchor::Right | Anchor::TopRight | Anchor::BottomRight => -w / 2.0,
        _ => 0.0,
    };
    let y = match anchor {
        Anchor::Top | Anchor::TopLeft | Anchor::TopRight => h / 2.0,
        Anchor::Bottom | Anchor::BottomLeft | Anchor::BottomRight => -h / 2.0,
        _ => 0.0,
    };
    [x, y]
}

/// The icon's box on screen, relative to the anchor: `[min_x, min_y, max_x, max_y]`, before rotation.
fn icon_bounds(icon: &SymbolIcon, entry: &IconEntry, scale: f64) -> [f64; 4] {
    let size = [f64::from(entry.size_dp[0]) * scale, f64::from(entry.size_dp[1]) * scale];
    let [cx, cy] = add(anchor_shift(icon.anchor, size), [f64::from(icon.offset_dp[0]), f64::from(icon.offset_dp[1])]);
    [cx - size[0] / 2.0, cy - size[1] / 2.0, cx + size[0] / 2.0, cy + size[1] / 2.0]
}

/// The direction of segment `segment` of `path` on screen, clockwise from east.
fn segment_angle(path: &[[f64; 2]], segment: usize) -> f64 {
    let (a, b) = (path[segment.min(path.len() - 2)], path[(segment + 1).min(path.len() - 1)]);
    (b[1] - a[1]).atan2(b[0] - a[0])
}

/// The point `distance` px along `path` from `anchor` (on segment `segment`), forward or (negative) backward, and the
/// path's forward direction there (a unit vector). `None` past either end.
fn along(path: &[[f64; 2]], segment: usize, anchor: [f64; 2], distance: f64) -> Option<([f64; 2], [f64; 2])> {
    let unit = |a: [f64; 2], b: [f64; 2]| {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let length = dx.hypot(dy);
        (length > 0.0).then(|| ([dx / length, dy / length], length))
    };
    let mut remaining = distance.abs();
    if distance >= 0.0 {
        let mut from = anchor;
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
        let mut from = anchor;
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

/// Collision shapes of one symbol at the current camera, in logical px, or `None` if it can't be shown.
#[allow(clippy::too_many_arguments)]
fn collision_shapes(
    shapes: &mut Shapes,
    paths: &mut PathCache,
    input: &FrameInput<'_>,
    tile: &DrawnTile<'_>,
    tile_index: u32,
    symbol: &level_core::symbol::Symbol,
    layer: &LayerFrame<'_>,
    values: &Values,
) -> Option<EntryShapes> {
    let transform = input.transform;
    let anchor = project(transform, tile.tile, symbol.anchor)?;
    let symbols = tile.symbols();
    let line = match &symbol.line {
        Some(line) => Some((paths.project(transform, tile_index, tile, line.path.clone())?, line.segment as usize)),
        None => None,
    };
    let base_angle = match (&line, layer.map_aligned) {
        (Some((path, segment)), true) => segment_angle(path, *segment),
        (None, true) => -transform.camera().bearing.to_radians(),
        _ => 0.0,
    };
    let padding = f64::from(values.padding);
    let icon = symbol.icon.as_ref().and_then(|icon| {
        let entry = input.icons.get(icon.id)?;
        let bounds = icon_bounds(icon, &entry, f64::from(values.icon_size));
        let angle = base_angle + f64::from(icon.rotate).to_radians();
        Some(turned_box(bounds, angle, padding, anchor))
    });
    let size = f64::from(values.text_size);
    let text = match &symbol.text {
        Some(SymbolText::Point { variants }) => {
            let start = shapes.boxes.len();
            // Text backgrounds collide too: the box reaches past the text by its padding.
            let extra = values.background.as_ref().map_or([0.0; 2], |b| b.padding.map(f64::from));
            for variant in &symbols.variants[variants.start as usize..variants.end as usize] {
                let b = variant.bounds_em.map(|v| f64::from(v) * size);
                let bounds = [b[0] - extra[0], b[1] - extra[1], b[2] + extra[0], b[3] + extra[1]];
                shapes.boxes.push(turned_box(bounds, base_angle, padding, anchor));
            }
            Some(TextShape::Boxes(start..shapes.boxes.len()))
        }
        // Upright on screen: straight text on the anchor, as a point label.
        Some(SymbolText::Line { width_em, .. }) if !layer.map_aligned => {
            let extra = values.background.as_ref().map_or([0.0; 2], |b| b.padding.map(f64::from));
            let [x0, y0, x1, y1] = straight_bounds(*width_em, size);
            let start = shapes.boxes.len();
            shapes.boxes.push(turned_box([x0 - extra[0], y0 - extra[1], x1 + extra[0], y1 + extra[1]], 0.0, padding, anchor));
            Some(TextShape::Boxes(start..shapes.boxes.len()))
        }
        Some(SymbolText::Line { width_em, .. }) => {
            let (path, segment) = line?;
            let half = f64::from(*width_em) * size / 2.0;
            let radius = size / 2.0 + padding;
            let start = shapes.circles.len();
            let steps = ((2.0 * half) / (radius * CIRCLE_SPACING)).ceil().max(1.0) as usize;
            for step in 0..=steps {
                let at = -half + 2.0 * half * step as f64 / steps as f64;
                // A label running off its projected line can't be shown.
                let (point, _) = along(path, segment, anchor, at)?;
                shapes.circles.push(CollisionCircle::new([point[0] as f32, point[1] as f32], radius as f32));
            }
            Some(TextShape::Circles(start..shapes.circles.len()))
        }
        None => None,
    };
    if text.is_none() && icon.is_none() {
        return None;
    }
    Some(EntryShapes { text, icon })
}

/// The box of a line label's text drawn straight: its length along x, one em across, centred on the anchor (line
/// labels are shaped centred on their line).
fn straight_bounds(width_em: f32, size: f64) -> [f64; 4] {
    let half = f64::from(width_em) * size / 2.0;
    [-half, -size / 2.0, half, size / 2.0]
}

/// Where quads go before batching.
struct Output<'a> {
    sorted: &'a mut Vec<(u64, AtlasPage, QuadInstance)>,
    boxes: &'a mut Vec<BoxInstance>,
}

/// Straight-alpha colour bytes, with alpha multiplied by `opacity`.
fn color_bytes(color: [f32; 4], opacity: f32) -> [u8; 4] {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [byte(color[0]), byte(color[1]), byte(color[2]), byte(color[3] * opacity)]
}

/// px × 8 in a byte (up to 31.9 px).
fn eighths(px: f32) -> u8 {
    (px * 8.0).round().clamp(0.0, 255.0) as u8
}

#[allow(clippy::too_many_arguments)]
fn draw_icon(
    out: &mut Output<'_>,
    order: u64,
    anchor: [f64; 2],
    base_angle: f64,
    icon: &SymbolIcon,
    entry: &IconEntry,
    values: &Values,
    opacity: SymbolOpacity,
) {
    let scale = f64::from(values.icon_size);
    let bounds = icon_bounds(icon, entry, scale);
    let angle = base_angle + f64::from(icon.rotate).to_radians();
    let center = add(anchor, rotate([(bounds[0] + bounds[2]) / 2.0, (bounds[1] + bounds[3]) / 2.0], angle));
    let alpha = values.icon_opacity * opacity.icon;
    let (page, color) = match entry.kind {
        IconKind::Sdf => (AtlasPage::SdfIcon(entry.page), color_bytes(values.icon_color, alpha)),
        // Colour icons show as they are; the tint only carries the opacity.
        IconKind::Color => (AtlasPage::ColorIcon(entry.page), color_bytes([1.0; 4], alpha)),
    };
    out.sorted.push((
        order,
        page,
        QuadInstance {
            center: [center[0] as f32, center[1] as f32],
            rect: entry.rect,
            angle: QuadInstance::encode_angle(angle as f32),
            scale: QuadInstance::encode_scale(values.icon_size / entry.texels_per_dp),
            color,
            ..QuadInstance::default()
        },
    ));
}

/// A glyph quad with the text's paint.
fn glyph_quad(
    center: [f64; 2],
    angle: f64,
    slant: f32,
    rect: [u16; 4],
    values: &Values,
    opacity: SymbolOpacity,
) -> QuadInstance {
    let alpha = values.text_opacity * opacity.text;
    QuadInstance {
        center: [center[0] as f32, center[1] as f32],
        rect,
        angle: QuadInstance::encode_angle(angle as f32),
        scale: QuadInstance::encode_scale(values.text_size / SDF_PX_PER_EM),
        color: color_bytes(values.text_color, alpha),
        halo: color_bytes(values.halo_color, alpha),
        halo_width: eighths(values.halo_width),
        halo_blur: eighths(values.halo_blur),
        slant: slant.round().clamp(-45.0, 45.0) as i8,
        flags: 0,
    }
}

/// Draws straight text (a point label, or a line label kept upright) turned by `angle` around its anchor: its glyphs,
/// and its background box around `bounds` (px, relative to the anchor).
#[allow(clippy::too_many_arguments)]
fn draw_straight_text(
    out: &mut Output<'_>,
    order: u64,
    anchor: [f64; 2],
    angle: f64,
    slant: f32,
    glyphs: &[level_core::symbol::SymbolGlyph],
    bounds: [f64; 4],
    values: &Values,
    opacity: SymbolOpacity,
) {
    let size = f64::from(values.text_size);
    if let Some(background) = &values.background {
        let b = bounds;
        let center = add(anchor, rotate([(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0], angle));
        let alpha = values.text_opacity * opacity.text;
        let shadow = background.shadow.as_ref();
        out.boxes.push(BoxInstance {
            center: [center[0] as f32, center[1] as f32],
            half_size: [
                ((b[2] - b[0]) / 2.0) as f32 + background.padding[0],
                ((b[3] - b[1]) / 2.0) as f32 + background.padding[1],
            ],
            angle: angle as f32,
            radius: background.radius,
            color: color_bytes(background.color, alpha),
            shadow_color: shadow.map_or([0; 4], |s| color_bytes(s.color, alpha)),
            shadow_offset: shadow.map_or([0.0; 2], |s| s.offset),
            shadow_blur: shadow.map_or(0.0, |s| s.blur),
            _pad: 0.0,
        });
    }
    for glyph in glyphs {
        if glyph.atlas.is_empty() {
            continue;
        }
        let r = glyph.rect_em.map(|v| f64::from(v) * size);
        let center = add(anchor, rotate([(r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0], angle));
        let a = glyph.atlas;
        let quad = glyph_quad(center, angle, slant, [a.x, a.y, a.width, a.height], values, opacity);
        out.sorted.push((order, AtlasPage::Glyph(a.page), quad));
    }
}

/// A line label on screen: its projected line, the anchor on it, and the text's length in em.
struct LineText<'a> {
    path: &'a [[f64; 2]],
    segment: usize,
    anchor: [f64; 2],
    width_em: f32,
}

/// Draws a line label's glyphs along its projected line, turned over if it would read upside down (with
/// hysteresis: `flipped` is how it was drawn last frame). Returns how it was drawn, or `None` if it doesn't fit on the
/// line on screen.
#[allow(clippy::too_many_arguments)]
fn draw_line_text(
    out: &mut Output<'_>,
    order: u64,
    text: &LineText<'_>,
    flipped: bool,
    slant: f32,
    glyphs: &[level_core::symbol::SymbolGlyph],
    values: &Values,
    opacity: SymbolOpacity,
) -> Option<bool> {
    let size = f64::from(values.text_size);
    let half = f64::from(text.width_em) * size / 2.0;
    // Which way the label reads on screen: from its start to its end.
    let (start, _) = along(text.path, text.segment, text.anchor, -half)?;
    let (end, _) = along(text.path, text.segment, text.anchor, half)?;
    let direction = (end[1] - start[1]).atan2(end[0] - start[0]).abs();
    let limit = if flipped { FRAC_PI_2 - UPRIGHT_HYSTERESIS } else { FRAC_PI_2 + UPRIGHT_HYSTERESIS };
    let flip = direction > limit;
    let first = out.sorted.len();
    for glyph in glyphs {
        if glyph.atlas.is_empty() {
            continue;
        }
        let r = glyph.rect_em.map(|v| f64::from(v) * size);
        let (x, y) = ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0);
        // Turned over, the label runs backwards along the line and its glyphs are upside down relative to it.
        let Some((point, dir)) = along(text.path, text.segment, text.anchor, if flip { -x } else { x }) else {
            out.sorted.truncate(first);
            return None;
        };
        let dir = if flip { [-dir[0], -dir[1]] } else { dir };
        // Across the line: y down is to the right of the reading direction.
        let normal = [-dir[1], dir[0]];
        let center = [point[0] + normal[0] * y, point[1] + normal[1] * y];
        let angle = dir[1].atan2(dir[0]);
        let a = glyph.atlas;
        let quad = glyph_quad(center, angle, slant, [a.x, a.y, a.width, a.height], values, opacity);
        out.sorted.push((order, AtlasPage::Glyph(a.page), quad));
    }
    Some(flip)
}

/// The symbol layers shown this frame, by style layer index.
struct Layers<'s> {
    layers: FxHashMap<u32, LayerFrame<'s>>,
}

impl<'s> Layers<'s> {
    fn new(input: &FrameInput<'s>) -> Self {
        let zoom = input.transform.camera().zoom;
        let cx = EvalContext::new(input.palette).with_zoom(zoom);
        let document = input.style.style.document();
        let mut layers = FxHashMap::default();
        for compiled in &input.style.layers {
            if !matches!(compiled.draw, DrawKind::Symbol { .. }) || zoom < compiled.min_zoom || zoom >= compiled.max_zoom {
                continue;
            }
            let Some(style_layer) = document.layers().get(compiled.index as usize) else { continue };
            let LayerKind::Symbol(symbol) = &style_layer.kind else { continue };
            layers.insert(compiled.index, LayerFrame::new(symbol, &cx, zoom));
        }
        Self { layers }
    }

    fn get(&self, layer: u32) -> Option<&LayerFrame<'s>> {
        self.layers.get(&layer)
    }
}

/// A symbol layer's values this frame, where they're the same for every feature.
struct LayerFrame<'s> {
    symbol: &'s SymbolLayer,
    zoom: f64,
    map_aligned: bool,
    allow_overlap: bool,
    ignore_placement: bool,
    optional: bool,
    shared: Values,
}

/// A text background box's values.
#[derive(Clone, Debug, PartialEq)]
struct Background {
    color: [f32; 4],
    padding: [f32; 2],
    radius: f32,
    shadow: Option<BoxShadow>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BoxShadow {
    color: [f32; 4],
    blur: f32,
    offset: [f32; 2],
}

/// A symbol's sizes and paint, in logical px and straight-alpha gamma-space colours.
#[derive(Clone, Debug, PartialEq)]
struct Values {
    text_size: f32,
    text_color: [f32; 4],
    text_opacity: f32,
    halo_color: [f32; 4],
    halo_width: f32,
    halo_blur: f32,
    icon_size: f32,
    icon_color: [f32; 4],
    icon_opacity: f32,
    padding: f32,
    background: Option<Background>,
}

fn number(property: &Property<f64>, cx: &EvalContext<'_>) -> f32 {
    property.eval(cx) as f32
}

fn color(property: &Property<Color>, cx: &EvalContext<'_>) -> [f32; 4] {
    property.eval(cx).to_array()
}

impl<'s> LayerFrame<'s> {
    fn new(symbol: &'s SymbolLayer, cx: &EvalContext<'_>, zoom: f64) -> Self {
        let (layout, paint) = (&symbol.layout, &symbol.paint);
        let line = layout.placement != SymbolPlacement::Point;
        let map_aligned = match layout.text_rotation_alignment {
            RotationAlignment::Map => true,
            RotationAlignment::Viewport => false,
            RotationAlignment::Auto => line,
        };
        let background = paint.text_background.as_ref().map(|b| Background {
            color: color(&b.color, cx),
            padding: b.padding.eval(cx).map(|v| v as f32),
            radius: number(&b.radius, cx),
            shadow: b.shadow.as_ref().map(|s| BoxShadow {
                color: color(&s.color, cx),
                blur: number(&s.blur, cx),
                offset: s.offset.eval(cx).map(|v| v as f32),
            }),
        });
        let shared = Values {
            text_size: number(&layout.text_size, cx),
            text_color: color(&paint.text_color, cx),
            text_opacity: number(&paint.text_opacity, cx),
            halo_color: color(&paint.halo_color, cx),
            halo_width: number(&paint.halo_width, cx),
            halo_blur: number(&paint.halo_blur, cx),
            icon_size: number(&layout.icon_size, cx),
            icon_color: color(&paint.icon_color, cx),
            icon_opacity: number(&paint.icon_opacity, cx),
            padding: number(&layout.padding, cx),
            background,
        };
        Self {
            symbol,
            zoom,
            map_aligned,
            allow_overlap: layout.allow_overlap,
            ignore_placement: layout.ignore_placement,
            optional: layout.optional,
            shared,
        }
    }

    /// A symbol's values: the layer's, with those sampled per feature blended for the frame's zoom.
    fn values(
        &self,
        symbols: &TileSymbols,
        values: Option<u32>,
        eval_zoom: u8,
        blends: &mut Blends,
        input: &FrameInput<'_>,
    ) -> Values {
        let Some(feature) = values.and_then(|i| symbols.values.get(i as usize)) else { return self.shared.clone() };
        let t = blends.get(self, eval_zoom);
        let colors = input.palette;
        let mut out = self.shared.clone();
        let mix = |samples: [f32; 2], t: f32| samples[0] + (samples[1] - samples[0]) * t;
        let mix_color = |samples: [PaletteColor; 2], t: f32| {
            let [a, b] = samples.map(|c| c.resolve(colors));
            a.lerp(b, t).to_array()
        };
        let FeatureT { text_size, text_color, text_opacity, halo_color, halo_width, halo_blur, icon_size, icon_color, icon_opacity, background_color, background_radius, shadow_color, shadow_blur, shadow_offset } = t;
        let SymbolFeatureValues {
            text_size: fs,
            padding,
            text_color: fc,
            text_opacity: fo,
            halo_color: fhc,
            halo_width: fhw,
            halo_blur: fhb,
            background_color: fbc,
            background_padding: fbp,
            background_radius: fbr,
            shadow_color: fsc,
            shadow_blur: fsb,
            shadow_offset: fso,
            icon_size: fis,
            icon_color: fic,
            icon_opacity: fio,
        } = feature;
        if let Some(s) = fs {
            out.text_size = mix(*s, text_size);
        }
        if let Some(p) = padding {
            out.padding = *p;
        }
        if let Some(c) = fc {
            out.text_color = mix_color(*c, text_color);
        }
        if let Some(o) = fo {
            out.text_opacity = mix(*o, text_opacity);
        }
        if let Some(c) = fhc {
            out.halo_color = mix_color(*c, halo_color);
        }
        if let Some(w) = fhw {
            out.halo_width = mix(*w, halo_width);
        }
        if let Some(b) = fhb {
            out.halo_blur = mix(*b, halo_blur);
        }
        if let Some(s) = fis {
            out.icon_size = mix(*s, icon_size);
        }
        if let Some(c) = fic {
            out.icon_color = mix_color(*c, icon_color);
        }
        if let Some(o) = fio {
            out.icon_opacity = mix(*o, icon_opacity);
        }
        if let Some(background) = &mut out.background {
            if let Some(c) = fbc {
                background.color = mix_color(*c, background_color);
            }
            if let Some(p) = fbp {
                background.padding = *p;
            }
            if let Some(r) = fbr {
                background.radius = mix(*r, background_radius);
            }
            if let Some(shadow) = &mut background.shadow {
                if let Some(c) = fsc {
                    shadow.color = mix_color(*c, shadow_color);
                }
                if let Some(b) = fsb {
                    shadow.blur = mix(*b, shadow_blur);
                }
                if let Some([lower, upper]) = fso {
                    shadow.offset = [mix([lower[0], upper[0]], shadow_offset), mix([lower[1], upper[1]], shadow_offset)];
                }
            }
        }
        out
    }
}

/// The blend factors between per-feature samples' two zoom stops, per layer and evaluation zoom, computed once per
/// pass or frame.
#[derive(Default)]
struct Blends {
    factors: FxHashMap<(usize, u8), FeatureT>,
}

#[derive(Clone, Copy, Debug, Default)]
struct FeatureT {
    text_size: f32,
    text_color: f32,
    text_opacity: f32,
    halo_color: f32,
    halo_width: f32,
    halo_blur: f32,
    icon_size: f32,
    icon_color: f32,
    icon_opacity: f32,
    background_color: f32,
    background_radius: f32,
    shadow_color: f32,
    shadow_blur: f32,
    shadow_offset: f32,
}

/// The blend factor between a per-feature property's two samples.
fn factor<T: PropertyType>(property: &Property<T>, eval_zoom: u8, zoom: f64) -> f32 {
    let class = property.class();
    if class.depends_on_feature() && class.depends_on_zoom() {
        let z = f64::from(eval_zoom);
        property.zoom_stops(z, z + 1.0).factor(zoom)
    } else {
        0.0
    }
}

impl Blends {
    fn get(&mut self, layer: &LayerFrame<'_>, eval_zoom: u8) -> FeatureT {
        let key = (std::ptr::from_ref(layer.symbol) as usize, eval_zoom);
        *self.factors.entry(key).or_insert_with(|| {
            let (layout, paint, zoom) = (&layer.symbol.layout, &layer.symbol.paint, layer.zoom);
            let f = |p: &Property<f64>| factor(p, eval_zoom, zoom);
            let c = |p: &Property<Color>| factor(p, eval_zoom, zoom);
            let background = paint.text_background.as_ref();
            let shadow = background.and_then(|b| b.shadow.as_ref());
            FeatureT {
                text_size: f(&layout.text_size),
                text_color: c(&paint.text_color),
                text_opacity: f(&paint.text_opacity),
                halo_color: c(&paint.halo_color),
                halo_width: f(&paint.halo_width),
                halo_blur: f(&paint.halo_blur),
                icon_size: f(&layout.icon_size),
                icon_color: c(&paint.icon_color),
                icon_opacity: f(&paint.icon_opacity),
                background_color: background.map_or(0.0, |b| c(&b.color)),
                background_radius: background.map_or(0.0, |b| f(&b.radius)),
                shadow_color: shadow.map_or(0.0, |s| c(&s.color)),
                shadow_blur: shadow.map_or(0.0, |s| f(&s.blur)),
                shadow_offset: shadow.map_or(0.0, |s| factor(&s.offset, eval_zoom, zoom)),
            }
        })
    }
}
