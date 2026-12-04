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
//!    comes to rest: every symbol of every drawn tile is projected to the screen as collision shapes (a box per text
//!    variant, circles along a line label, the icon's box; each with its padding), sorted by priority (topmost layer
//!    first, then sort key, then labels already shown, longest first, then the feature's order in its tile and a hash
//!    of the label; a label in several tiles comes from the tile nearest the view's zoom first) and handed to
//!    [`Placement`], after the map's markers and the location puck's dot, which labels keep clear of ([`markers`],
//!    [`puck`]).
//! 3. **Draws** every placed or fading symbol at the current camera, with its fade opacity: its icon, its text (point
//!    labels at the variant placed, line labels walked glyph by glyph along their projected line and turned to read
//!    left to right, with 10° of hysteresis so they don't flip back and forth), and its text background box.
//!    Quads are batched bottom to top by layer, each layer's icons below its text, then the location puck, and icon
//!    markers above them all. Where the style puts a layer of another kind above symbol layers (an app's pins over the
//!    base map's labels), or a symbol layer with text backgrounds, the labels below it are cut off there
//!    ([`LabelCut`]), to be drawn before it.
//!
//! Between passes, labels keep their places and follow the camera, so a pan never makes labels jump; they only
//! appear, disappear or change anchors at a pass, fading over 200 ms.
//!
//! Values that vary per feature were sampled when the tile was built (`level_core::symbol`); the rest are evaluated
//! here once per layer and frame, with the frame's palette, so theme switches cross-fade labels too.

use std::collections::HashMap;
use std::f64::consts::{FRAC_PI_2, PI};
use std::hash::Hasher;
use std::sync::Arc;

use level_core::bucket::EXTENT;
use level_core::placement::{
    Candidate, CollisionBox, CollisionCircle, CollisionGrid, CrossTileIndex, MIN_SHOWN_NS, Placement, SHOW_DELAY_NS,
    Shape, SymbolOpacity, TileSymbol,
};
use level_core::symbol::{SymbolFeatureValues, SymbolIcon, SymbolText, TileSymbols};
use level_geo::{Camera, DVec2, MercatorPoint, Transform, WrappedTileId};
use level_render::{AtlasPage, BoxInstance, PuckPart, QuadBatch, QuadInstance};
use level_style::{
    Color, EvalContext, Layer, LayerKind, Palette, PaletteColor, Property, PropertyType, RotationAlignment,
    SymbolLayer, SymbolPlacement,
};
use level_text::{Anchor, IconAtlas, IconEntry, IconKind, SDF_PX_PER_EM};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::location::PuckFrame;
use crate::markers::MarkerId;
use crate::query::QueryRegion;
use crate::style::{CompiledStyle, DrawKind};
use crate::tiles::ReadyTile;

mod markers;
mod puck;
#[cfg(test)]
mod tests;

pub(crate) use markers::FrameMarkers;
use markers::{Change, MARKER_ORDER, MarkerState};
use puck::PuckState;

/// Placement runs at most this often while the camera pans.
const PLACEMENT_INTERVAL_NS: u64 = 100_000_000;
/// How far ahead a label about to show must still fit while the camera zooms, turns or tilts: its show delay and its
/// first stretch on screen (see [`MapSymbols::look_ahead`]).
const LOOK_AHEAD_NS: u64 = SHOW_DELAY_NS + MIN_SHOWN_NS;
/// The look-ahead checks this many cameras, evenly spread (about 80 ms apart): labels passing each other quicker than
/// that at the camera's speed would slip between them.
const LOOK_AHEAD_STEPS: u64 = 8;
/// How long a label that wouldn't fit ahead waits before it is a candidate again.
const WAIT_NS: u64 = 100_000_000;
/// How long new labels wait for the view's tiles to arrive (see [`MapSymbols::update`]).
const VIEW_WAIT_NS: u64 = 500_000_000;
/// A line label turns over once it points this far past vertical, and back once it's this far on the other side.
const UPRIGHT_HYSTERESIS: f64 = 10.0 * PI / 180.0;
/// Line labels collide as circles this far apart, in radii.
const CIRCLE_SPACING: f64 = 1.0;

/// A tile drawn this frame that has symbols (or, inside [`MapSymbols`], one gone whose labels are fading out).
#[derive(Clone, Copy)]
pub(crate) struct DrawnTile<'a> {
    /// Its source's index in the style.
    pub source: u32,
    pub tile: WrappedTileId,
    symbols: &'a Arc<TileSymbols>,
    /// Its symbols' per-feature values as shown: theirs, or as feature state changes left them.
    values: &'a [SymbolFeatureValues],
    /// The zoom its symbols were laid out at.
    eval_zoom: u8,
    /// Which build of the tile this is.
    build: u64,
}

impl<'a> DrawnTile<'a> {
    /// A drawn tile's symbols; `None` if it has none.
    pub fn new(source: u32, tile: WrappedTileId, ready: &'a ReadyTile) -> Option<Self> {
        let symbols = ready.symbols.as_ref().filter(|s| !s.is_empty())?;
        let values = ready.state.symbol_values.as_deref().unwrap_or(&symbols.values);
        Some(Self { source, tile, symbols, values, eval_zoom: ready.eval_zoom, build: ready.build })
    }

    fn symbols(&self) -> &'a TileSymbols {
        self.symbols
    }

    /// Its symbols' per-feature values ([`TileSymbols::values`], as feature state left them).
    fn values(&self) -> &'a [SymbolFeatureValues] {
        self.values
    }

    /// What tells this build of the tile from every other.
    fn key(&self) -> TileKey {
        (self.source, self.tile, self.build)
    }
}

/// A tile build: its source, the tile, and the build ([`ReadyTile::build`]).
type TileKey = (u32, WrappedTileId, u64);

/// A label or icon a query found ([`MapSymbols::hits`]): its tile build, style layer, and feature in the tile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SymbolHit {
    /// Its source's index in the style.
    pub source: u32,
    pub tile: WrappedTileId,
    /// Which build of the tile ([`ReadyTile::build`]).
    pub build: u64,
    /// The style layer's position in the style document now (not its key: runtime edits move layers).
    pub layer: u32,
    /// The feature's position in its tile layer.
    pub feature: u32,
    /// Where it's shown, logical px: `[min_x, min_y, max_x, max_y]` around its shown text and icon (their collision
    /// shapes, padding included).
    pub rect: [f64; 4],
}

/// What a frame's symbols depend on.
pub(crate) struct FrameInput<'a> {
    pub transform: &'a Transform,
    pub style: &'a CompiledStyle,
    /// The frame's palette (a blend during a theme switch).
    pub palette: &'a Palette,
    /// Every drawn tile with symbols, of every source.
    pub tiles: Vec<DrawnTile<'a>>,
    pub icons: &'a IconAtlas,
    /// The frame's time.
    pub now_ns: u64,
    /// The camera is moving (a gesture, an animation or momentum).
    pub moving: bool,
    /// Tiles the view needs are still on their way.
    pub loading: bool,
    /// The map's markers.
    pub markers: FrameMarkers<'a>,
    /// The location puck, where it is this frame; `None` while it's hidden.
    pub puck: Option<&'a PuckFrame>,
}

/// An indexed tile: its build, its symbols and their cross-tile ids.
struct Indexed {
    build: u64,
    eval_zoom: u8,
    symbols: Arc<TileSymbols>,
    ids: Vec<u32>,
}

/// A tile build no longer drawn (gone, or replaced by a rebuild), kept while labels drawn from it fade out.
struct Leaving {
    source: u32,
    tile: WrappedTileId,
    eval_zoom: u8,
    build: u64,
    symbols: Arc<TileSymbols>,
}

impl Leaving {
    fn tile(&self) -> DrawnTile<'_> {
        DrawnTile {
            source: self.source,
            tile: self.tile,
            symbols: &self.symbols,
            values: &self.symbols.values,
            eval_zoom: self.eval_zoom,
            build: self.build,
        }
    }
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

impl Drawn {
    fn key(&self) -> TileKey {
        (self.source, self.tile, self.build)
    }
}

/// When the last pass ran, and what it saw.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pass {
    time_ns: u64,
    camera: Camera,
    size: [f64; 2],
}

/// How fast the camera zooms, turns and tilts, per nanosecond: what moves labels relative to each other.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Motion {
    zoom: f64,
    bearing: f64,
    pitch: f64,
}

impl Motion {
    /// From the camera a frame ago to this one.
    fn between(from: &Camera, to: &Camera, elapsed_ns: u64) -> Self {
        if elapsed_ns == 0 {
            return Self::default();
        }
        let t = elapsed_ns as f64;
        // The short way round.
        let turn = (to.bearing - from.bearing + 540.0).rem_euclid(360.0) - 180.0;
        Self { zoom: (to.zoom - from.zoom) / t, bearing: turn / t, pitch: (to.pitch - from.pitch) / t }
    }

    fn is_still(&self) -> bool {
        *self == Self::default()
    }

    /// Where the camera will be `ahead_ns` from now if it keeps moving so.
    fn ahead(&self, camera: &Camera, ahead_ns: u64) -> Camera {
        let t = ahead_ns as f64;
        Camera {
            zoom: camera.zoom + self.zoom * t,
            bearing: camera.bearing + self.bearing * t,
            pitch: camera.pitch + self.pitch * t,
            ..*camera
        }
    }
}

/// Labels drawn below a layer of another kind that the style puts above symbol layers, or below a symbol layer with
/// text backgrounds: the frame's boxes and batches from where the cut before ended (or the start) up to these ends. The
/// renderer's `SymbolCut`, by style layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LabelCut {
    /// The style index of the layer they're drawn below.
    pub layer: u32,
    /// Where they end in [`MapSymbols::boxes`] (exclusive).
    pub boxes: usize,
    /// Where they end in [`MapSymbols::batches`] (exclusive).
    pub batches: usize,
}

/// One map's labels and icons: placement state, and the quads of the last frame.
#[derive(Default)]
pub(crate) struct MapSymbols {
    index: CrossTileIndex,
    placement: Placement,
    indexed: HashMap<(u32, WrappedTileId), Indexed>,
    /// Tile builds no longer drawn whose labels are fading out.
    leaving: Vec<Leaving>,
    last_pass: Option<Pass>,
    /// Tiles changed since the last pass.
    stale: bool,
    /// The last frame's camera and time, for the camera's [`Motion`].
    last_frame: Option<(Camera, u64)>,
    /// Labels that wouldn't have fit a moment later when they were about to show, and until when they aren't
    /// candidates (see [`MapSymbols::look_ahead`]).
    waiting: FxHashMap<u32, u64>,
    /// Since when the view's tiles have been loading, if they are.
    loading_since: Option<u64>,
    /// The last pass held new labels back while the view loaded.
    held: bool,
    drawn: Vec<Drawn>,
    /// Line labels drawn turned over (to read left to right), by id.
    flipped: FxHashMap<u32, bool>,
    /// The frame's quads, boxes and batches, for the renderer.
    pub quads: Vec<QuadInstance>,
    pub boxes: Vec<BoxInstance>,
    pub batches: Vec<QuadBatch>,
    /// How many of `batches` (the labels') are drawn below the puck; the rest are the markers'.
    pub below_puck: usize,
    /// Where the labels are cut by the style's layers of other kinds, bottom first.
    pub cuts: Vec<LabelCut>,
    /// Scratch: the frame's boxes with their order, and the style layers that cut the labels.
    sorted_boxes: Vec<(u64, BoxInstance)>,
    cut_layers: Vec<u32>,
    /// The frame's location puck, bottom first.
    pub puck_parts: Vec<PuckPart>,
    /// The last pass's symbols in placement order (its candidates, the same order).
    entries: Vec<Entry>,
    /// Scratch.
    unsorted: Vec<Entry>,
    /// Scratch: a label's tie from its copy nearest the view's zoom, by id: (distance, finer first, tie).
    ties: FxHashMap<u32, (u8, u8, u32)>,
    order: Vec<(u128, u32)>,
    shapes: Shapes,
    /// Shapes of labels fading out without a candidate, to see whether they can still be seen.
    leftover: Shapes,
    /// A line label's stretch of line (see [`stretch`]).
    stretch: Vec<([f64; 2], f64)>,
    paths: PathCache,
    sorted: Vec<(u64, AtlasPage, QuadInstance)>,
    /// Look-ahead scratch: shapes and projected lines at a camera ahead, and a grid of them.
    ahead_shapes: Shapes,
    ahead_paths: PathCache,
    ahead_grid: CollisionGrid,
    /// The map's markers in placement and drawing.
    markers: MarkerState,
    /// The location puck in placement.
    puck: PuckState,
    /// Markers or the puck moved since the last pass: labels are placed around them again at the next.
    obstacles_moved: bool,
    /// How many candidates of the last pass were markers or the puck: they come first, before
    /// [`entries`](Self::entries).
    marker_count: usize,
}

impl MapSymbols {
    /// Whether labels are still settling: a pass is due (tiles, markers or the puck changed), labels are fading, or new
    /// ones wait for the view's tiles.
    pub fn is_settling(&self, now_ns: u64) -> bool {
        self.stale || self.obstacles_moved || self.held || self.placement.is_fading(now_ns)
    }

    /// Forgets every tile and label (a new style).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The topmost clickable icon marker drawn at `position` (logical px) in the last frame.
    pub fn marker_at(&self, position: DVec2) -> Option<MarkerId> {
        self.markers.hit(position)
    }

    /// The labels and icons shown in `region` at `input`'s camera, in the order they're drawn: where each came from.
    /// A label counts where its text is shown, an icon where it is (their collision shapes, padding included).
    pub fn hits(&self, input: &FrameInput<'_>, region: &QueryRegion) -> Vec<SymbolHit> {
        let layers = Layers::new(input);
        let viewport = input.transform.viewport();
        let area = [0.0, 0.0, viewport.width, viewport.height];
        let tiles: FxHashMap<TileKey, (u32, &DrawnTile<'_>)> =
            input.tiles.iter().enumerate().map(|(i, t)| (t.key(), (i as u32, t))).collect();
        let (mut shapes, mut paths, mut blends) = (Shapes::default(), PathCache::default(), Blends::default());
        let mut out = Vec::new();
        for drawn in &self.drawn {
            let Some(&(tile_index, tile)) = tiles.get(&drawn.key()) else { continue };
            let opacity = self.placement.opacity(drawn.id, input.now_ns);
            if opacity.is_hidden() {
                continue;
            }
            let symbols = tile.symbols();
            let symbol = &symbols.symbols[drawn.symbol as usize];
            let Some(layer) = layers.get(symbol.layer) else { continue };
            let values = layer.values(tile.values(), symbol.values, tile.eval_zoom, &mut blends, input);
            let place = Place { input, area, tile, tile_index, symbol, layer, values: &values };
            shapes.clear();
            let Some(entry) = collision_shapes(&mut shapes, &mut paths, &place) else { continue };
            let text = opacity.text > 0.0
                && match &entry.text {
                    Some(TextShape::Boxes(range)) => {
                        shapes.boxes[range.clone()].iter().any(|b| region.touches_box(b.min, b.max))
                    }
                    Some(TextShape::Circles(range)) => {
                        shapes.circles[range.clone()].iter().any(|c| region.touches_circle(c.center, c.radius))
                    }
                    None => false,
                };
            let icon = opacity.icon > 0.0 && entry.icon.is_some_and(|b| region.touches_box(b.min, b.max));
            if text || icon {
                let mut rect = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
                let mut grow = |min: [f32; 2], max: [f32; 2]| {
                    rect = [
                        rect[0].min(f64::from(min[0])),
                        rect[1].min(f64::from(min[1])),
                        rect[2].max(f64::from(max[0])),
                        rect[3].max(f64::from(max[1])),
                    ];
                };
                if opacity.text > 0.0 {
                    match &entry.text {
                        Some(TextShape::Boxes(range)) => {
                            shapes.boxes[range.clone()].iter().for_each(|b| grow(b.min, b.max))
                        }
                        Some(TextShape::Circles(range)) => shapes.circles[range.clone()].iter().for_each(|c| {
                            let [x, y] = c.center;
                            grow([x - c.radius, y - c.radius], [x + c.radius, y + c.radius]);
                        }),
                        None => {}
                    }
                }
                if let Some(b) = entry.icon.filter(|_| opacity.icon > 0.0) {
                    grow(b.min, b.max);
                }
                out.push(SymbolHit {
                    source: tile.source,
                    tile: tile.tile,
                    build: tile.build,
                    layer: layer.order,
                    feature: symbol.feature,
                    rect,
                });
            }
        }
        out
    }

    /// A marker's icon changed size: labels are placed around it again at once.
    #[cfg_attr(not(all(target_os = "android", feature = "vulkan")), allow(dead_code))]
    pub fn markers_resized(&mut self) {
        self.stale = true;
    }

    /// Symbol layers were edited at runtime (removed, or how their labels collide changed): labels are placed again
    /// at once. Those that stay keep their state.
    pub fn restyled(&mut self) {
        self.stale = true;
    }

    /// How far the colliding markers have faded in or out at `now_ns` (0–1), for view markers' layout.
    pub fn marker_fades(&self, markers: &FrameMarkers<'_>, now_ns: u64) -> Vec<(MarkerId, f32)> {
        self.markers.fades(markers, &self.placement, now_ns)
    }

    /// Indexes, places (when due) and draws the frame's symbols into [`quads`](Self::quads),
    /// [`boxes`](Self::boxes) and [`batches`](Self::batches). Returns whether labels are still fading, so frames
    /// must keep coming.
    pub fn update(&mut self, input: &FrameInput<'_>) -> bool {
        self.sync_index(&input.tiles);
        let markers = self.markers.sync(&mut self.index, &input.markers);
        let puck = self.puck.sync(&mut self.index, input.puck, input.icons);
        for change in [markers, puck] {
            match change {
                Change::Reshaped => self.stale = true,
                Change::Moved => self.obstacles_moved = true,
                Change::None => {}
            }
        }
        // The drawn tiles, then those gone whose labels are fading out.
        let leaving = std::mem::take(&mut self.leaving);
        let mut tiles = input.tiles.clone();
        let live = tiles.len();
        tiles.extend(leaving.iter().map(Leaving::tile));
        let layers = Layers::new(input);
        let viewport = input.transform.viewport();
        let size = [viewport.width, viewport.height];
        let camera = *input.transform.camera();
        let motion = match self.last_frame {
            Some((last, time)) if input.moving => Motion::between(&last, &camera, input.now_ns.saturating_sub(time)),
            _ => Motion::default(),
        };
        self.last_frame = Some((camera, input.now_ns));
        // While the view's tiles arrive, new labels wait for them (for at most `VIEW_WAIT_NS`), so they start from the
        // whole view rather than from whichever tile came first: the same view ends up with the same labels, whatever
        // order its tiles came in. Labels already shown carry on.
        match (input.loading, self.loading_since) {
            (true, None) => self.loading_since = Some(input.now_ns),
            (false, _) => self.loading_since = None,
            (true, Some(_)) => {}
        }
        let holding = self.loading_since.is_some_and(|since| input.now_ns < since.saturating_add(VIEW_WAIT_NS));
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
                let interval = input.now_ns.saturating_sub(pass.time_ns) >= PLACEMENT_INTERVAL_NS;
                self.stale
                    || (self.held && !holding)
                    || (moved && (reshaped || !input.moving))
                    || ((moved || self.obstacles_moved) && interval)
            }
        };
        if due {
            self.place(input, &tiles[..live], &tiles[live..], &layers, motion, holding);
            self.last_pass = Some(Pass { time_ns: input.now_ns, camera, size });
            self.stale = false;
            self.held = holding;
            self.obstacles_moved = false;
        }
        self.draw(input, &tiles, &layers);
        drop(tiles);
        let fading = self.placement.is_fading(input.now_ns);
        if fading {
            self.leaving = leaving;
            let drawn = &self.drawn;
            self.leaving.retain(|l| drawn.iter().any(|d| d.key() == (l.source, l.tile, l.build)));
        } else if !leaving.is_empty() {
            // Everything has faded: labels of tiles gone are gone.
            self.drawn.retain(|d| !leaving.iter().any(|l| d.key() == (l.source, l.tile, l.build)));
        }
        // Moved markers or a moved puck need a pass soon, even if nothing else moves.
        fading || self.obstacles_moved
    }

    /// Brings the cross-tile index in line with the drawn tiles. New and rebuilt tiles are indexed before the tiles no
    /// longer drawn are dropped, so labels carry their ids over from the tiles they replace (a parent's to its
    /// children when zooming in, and the other way round). Builds no longer drawn are kept as [`Leaving`] tiles.
    fn sync_index(&mut self, tiles: &[DrawnTile<'_>]) {
        let drawn: HashMap<(u32, WrappedTileId), u64> = tiles.iter().map(|t| ((t.source, t.tile), t.build)).collect();
        let gone: Vec<(u32, WrappedTileId)> =
            self.indexed.keys().filter(|key| !drawn.contains_key(key)).copied().collect();
        for tile in tiles {
            let key = (tile.source, tile.tile);
            if let Some(old) = self.indexed.get(&key) {
                if old.build == tile.build {
                    continue;
                }
                self.leaving.push(Leaving {
                    source: tile.source,
                    tile: tile.tile,
                    eval_zoom: old.eval_zoom,
                    build: old.build,
                    symbols: old.symbols.clone(),
                });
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
            let (build, eval_zoom, symbols) = (tile.build, tile.eval_zoom, tile.symbols.clone());
            self.indexed.insert(key, Indexed { build, eval_zoom, symbols, ids });
            self.stale = true;
        }
        for key in gone {
            self.index.remove_tile(key.0, key.1);
            if let Some(old) = self.indexed.remove(&key) {
                let (eval_zoom, build, symbols) = (old.eval_zoom, old.build, old.symbols);
                self.leaving.push(Leaving { source: key.0, tile: key.1, eval_zoom, build, symbols });
            }
            self.stale = true;
        }
    }

    /// A placement pass over every symbol of every drawn tile (`tiles`), with the camera moving so (`motion`); while
    /// `holding`, only labels already shown are candidates (new ones wait for the view's tiles). What the last pass
    /// drew that has no candidate now, because its tile is gone (`leaving` holds it) or its layer left its zoom range,
    /// is drawn on where it was while it fades out.
    fn place(
        &mut self,
        input: &FrameInput<'_>,
        tiles: &[DrawnTile<'_>],
        leaving: &[DrawnTile<'_>],
        layers: &Layers<'_>,
        motion: Motion,
        holding: bool,
    ) {
        let transform = input.transform;
        let ideal_zoom = transform.camera().zoom.floor();
        let viewport = transform.viewport();
        let margin = f64::from(self.placement.margin());
        let area = [-margin, -margin, viewport.width + margin, viewport.height + margin];
        let now = input.now_ns;
        // Labels wait only while the camera zooms, turns or tilts.
        if motion.is_still() {
            self.waiting.clear();
        } else {
            self.waiting.retain(|_, until| *until > now);
        }
        // Where the zoom will be once a label about to show has had its first stretch on screen.
        let zoom_ahead = motion.ahead(transform.camera(), LOOK_AHEAD_NS).zoom;
        // Every symbol that could be placed, with its shapes at this camera (in tile order: the order doesn't matter
        // yet, and shapes left out needn't be sorted).
        self.unsorted.clear();
        self.shapes.clear();
        self.paths.clear();
        let mut blends = Blends::default();
        for (tile_index, tile) in tiles.iter().enumerate() {
            let Some(indexed) = self.indexed.get(&(tile.source, tile.tile)) else { continue };
            let distance = (f64::from(tile.tile.id.z) - ideal_zoom).abs() as u8;
            let symbols = tile.symbols();
            for (symbol_index, symbol) in symbols.symbols.iter().enumerate() {
                let Some(layer) = layers.placeable(symbol.layer) else { continue };
                let id = indexed.ids[symbol_index];
                if self.waiting.contains_key(&id) {
                    continue;
                }
                if holding {
                    let shown = self.placement.shown(id, now);
                    if !(shown.text || shown.icon) {
                        continue;
                    }
                }
                let values = layer.values(tile.values(), symbol.values, tile.eval_zoom, &mut blends, input);
                let tile_index = tile_index as u32;
                let place = Place { input, area, tile, tile_index, symbol, layer, values: &values };
                let Some(shapes) = collision_shapes(&mut self.shapes, &mut self.paths, &place) else { continue };
                self.unsorted.push(Entry {
                    leaving: !layer.range.contains(&zoom_ahead),
                    layer: layer.order,
                    sort_key: symbol.sort_key,
                    placed_since: self.placement.placed_since(id).unwrap_or(u64::MAX),
                    id,
                    tie: tie(tile.tile, symbol),
                    zoom_distance: distance,
                    tile: tile_index,
                    symbol: symbol_index as u32,
                    shapes,
                });
            }
        }
        // A label in tiles of two zooms (a fallback parent and its child) ranks as its copy nearest the view's zoom,
        // with its copies side by side. Tiles of one zoom never share labels.
        if tiles.iter().any(|t| t.tile.id.z != tiles[0].tile.id.z) {
            self.ties.clear();
            for entry in &self.unsorted {
                let copy = (entry.zoom_distance, u8::MAX - tiles[entry.tile as usize].tile.id.z, entry.tie);
                self.ties.entry(entry.id).and_modify(|best| *best = (*best).min(copy)).or_insert(copy);
            }
            for entry in &mut self.unsorted {
                entry.tie = self.ties[&entry.id].2;
            }
        }
        // Labels staying first, then topmost layer, sort key, labels shown longest, tie; the same label from the tile
        // nearest the view's zoom first; ties (none but the same label twice in tiles equally far from the view's
        // zoom) in tile order.
        self.order.clear();
        self.order.extend(self.unsorted.iter().enumerate().map(|(i, e)| (e.priority(), i as u32)));
        self.order.sort_unstable();
        self.entries.clear();
        self.entries.extend(self.order.iter().map(|&(_, i)| self.unsorted[i as usize].clone()));

        // The markers and the puck's dot first, then labels.
        let mut candidates: Vec<Candidate<'_>> = self.markers.candidates(transform, input.icons, &input.markers, area);
        candidates.extend(self.puck.candidate(transform, input.icons, input.puck));
        self.marker_count = candidates.len();
        candidates.extend(self.entries.iter().map(|entry| {
            let layer = layers.placeable(tiles[entry.tile as usize].symbols().symbols[entry.symbol as usize].layer);
            let layer = layer.expect("only placeable layers have entries");
            let text = entry.shapes.text.as_ref().map(|text| match text {
                TextShape::Boxes(range) => Shape::Boxes(&self.shapes.boxes[range.clone()]),
                TextShape::Circles(range) => Shape::Circles(&self.shapes.circles[range.clone()]),
            });
            Candidate {
                id: entry.id,
                text,
                icon: entry.shapes.icon,
                allow_overlap: layer.allow_overlap,
                ignore_placement: layer.ignore_placement,
                optional: layer.optional,
                obstacle: false,
            }
        }));
        self.placement.place(&candidates, [viewport.width as f32, viewport.height as f32], input.now_ns);
        if !motion.is_still() {
            self.look_ahead(input, tiles, layers, area, motion, &mut blends);
        }
        let results = &self.placement.results()[self.marker_count..];
        let previous = std::mem::take(&mut self.drawn);
        // The candidates placed or still visible (the others stay hidden until the next pass).
        let mut ids = FxHashSet::default();
        for (entry, result) in self.entries.iter().zip(results) {
            if result.duplicate || !ids.insert(entry.id) {
                continue;
            }
            if !(result.text || result.icon) && self.placement.opacity(entry.id, input.now_ns).is_hidden() {
                continue;
            }
            let tile = &tiles[entry.tile as usize];
            self.drawn.push(Drawn {
                source: tile.source,
                tile: tile.tile,
                build: tile.build,
                symbol: entry.symbol,
                id: entry.id,
            });
        }
        // What was drawn and has no candidate now fades out where it is, if it can still be seen there. (Without a
        // candidate, a label of a drawn tile and placeable layer is beyond the placement area or can't be shown.)
        let available: FxHashMap<TileKey, (u32, &DrawnTile<'_>)> =
            tiles.iter().chain(leaving).enumerate().map(|(i, t)| (t.key(), (i as u32, t))).collect();
        for drawn in previous {
            let Some(&(tile_index, tile)) = available.get(&drawn.key()) else { continue };
            if ids.contains(&drawn.id) || self.placement.opacity(drawn.id, input.now_ns).is_hidden() {
                continue;
            }
            let symbols = tile.symbols();
            let symbol = &symbols.symbols[drawn.symbol as usize];
            let Some(layer) = layers.get(symbol.layer) else { continue };
            let values = layer.values(tile.values(), symbol.values, tile.eval_zoom, &mut blends, input);
            let place = Place { input, area, tile, tile_index, symbol, layer, values: &values };
            self.leftover.clear();
            if collision_shapes(&mut self.leftover, &mut self.paths, &place).is_some() {
                ids.insert(drawn.id);
                self.drawn.push(drawn);
            }
        }
    }

    /// While the camera zooms, turns or tilts, labels slide into each other, and a label that has just come must go
    /// again if it meets one shown longer or ranked higher: a blink. So a label the pass placed that isn't shown yet
    /// (it is waiting out its show delay) is checked where the camera will be if it keeps moving so, at
    /// [`LOOK_AHEAD_STEPS`] instants up to the end of its first [`MIN_SHOWN_NS`] on screen, against the labels shown
    /// now and the arrivals ranked above it. One that would collide, no longer fit its line while still in view, leave
    /// with its layer's zoom range, or leave its tile's layout (a line label above the level the zoom is heading
    /// for) by then [waits](Self::waiting) for [`WAIT_NS`] instead of showing, and blocks nothing meanwhile; labels
    /// already shown are never held back.
    fn look_ahead(
        &mut self,
        input: &FrameInput<'_>,
        tiles: &[DrawnTile<'_>],
        layers: &Layers<'_>,
        area: [f64; 4],
        motion: Motion,
        blends: &mut Blends,
    ) {
        let now = input.now_ns;
        // (entry, text, icon, arriving, reach): the parts shown now, or placed and on their way, and how far from its
        // anchor its shapes reach (px, now; a label's size hardly changes in a look-ahead).
        let mut labels = Vec::new();
        let results = &self.placement.results()[self.marker_count..];
        for (index, (entry, result)) in self.entries.iter().zip(results).enumerate() {
            if result.duplicate {
                continue;
            }
            let shown = self.placement.shown(entry.id, now);
            let (text, icon, arriving) = if shown.text || shown.icon {
                (shown.text, shown.icon, false)
            } else if result.text || result.icon {
                (result.text, result.icon, true)
            } else {
                continue;
            };
            let tile = &tiles[entry.tile as usize];
            let symbol = &tile.symbols().symbols[entry.symbol as usize];
            let Some(anchor) = project(input.transform, tile.tile, symbol.anchor) else { continue };
            labels.push((index, text, icon, arriving, self.shapes.reach(&entry.shapes, anchor)));
        }
        if !labels.iter().any(|l| l.3) {
            return;
        }
        let camera = *input.transform.camera();
        let viewport = *input.transform.viewport();
        let [x0, y0, x1, y1] = area.map(|v| v as f32);
        // Arrivals would go again as soon as they came if the camera is leaving their layer's zoom range, or zooming out
        // below their line's level (the tile is laid out again without them, or replaced by its parent).
        let lowest = camera.zoom.min(motion.ahead(&camera, LOOK_AHEAD_NS).zoom).floor();
        let mut late: FxHashSet<u32> = labels
            .iter()
            .filter(|l| l.3)
            .map(|l| &self.entries[l.0])
            .filter(|entry| {
                let symbol = &tiles[entry.tile as usize].symbols().symbols[entry.symbol as usize];
                entry.leaving || symbol.line.as_ref().is_some_and(|line| lowest < f64::from(line.level))
            })
            .map(|entry| entry.id)
            .collect();
        let mut arrivals: Vec<([f64; 2], f64)> = Vec::new();
        for step in 1..=LOOK_AHEAD_STEPS {
            let ahead_ns = LOOK_AHEAD_NS * step / LOOK_AHEAD_STEPS;
            let transform = Transform::new(motion.ahead(&camera, ahead_ns), viewport);
            let ahead = FrameInput { transform: &transform, tiles: Vec::new(), ..*input };
            self.ahead_grid.reset(CollisionBox::new([x0, y0], [x1, y1]));
            self.ahead_paths.clear();
            // Where the arrivals will be: a label shown now matters only if it comes within reach of one.
            arrivals.clear();
            for &(index, .., reach) in labels.iter().filter(|l| l.3) {
                let entry = &self.entries[index];
                let tile = &tiles[entry.tile as usize];
                let anchor = project(&transform, tile.tile, tile.symbols().symbols[entry.symbol as usize].anchor);
                if let Some(anchor) = anchor.filter(|_| !late.contains(&entry.id)) {
                    arrivals.push((anchor, reach));
                }
            }
            if arrivals.is_empty() {
                continue;
            }
            // The markers and the puck's dot first: they move with the map too, and labels keep clear of them.
            let dot = input.puck.and_then(|p| puck::obstacle(&transform, input.icons, p));
            for obstacle in self.markers.obstacles(&transform, input.icons, &input.markers).chain(dot) {
                self.ahead_grid.insert_box(&obstacle);
            }
            // Then the labels shown, then arrivals in placement order.
            for arriving in [false, true] {
                for &(index, text, icon, _, reach) in labels.iter().filter(|l| l.3 == arriving) {
                    let entry = &self.entries[index];
                    if late.contains(&entry.id) {
                        continue;
                    }
                    let tile = &tiles[entry.tile as usize];
                    let symbols = tile.symbols();
                    let symbol = &symbols.symbols[entry.symbol as usize];
                    if !arriving {
                        let Some(at) = project(&transform, tile.tile, symbol.anchor) else { continue };
                        // A quarter more reach, for sizes that grow with the zoom.
                        let near = |&(a, r): &([f64; 2], f64)| (at[0] - a[0]).hypot(at[1] - a[1]) <= 1.25 * (reach + r);
                        if !arrivals.iter().any(near) {
                            continue;
                        }
                    }
                    let Some(layer) = layers.placeable(symbol.layer) else { continue };
                    let values = layer.values(tile.values(), symbol.values, tile.eval_zoom, blends, input);
                    let place =
                        Place { input: &ahead, area, tile, tile_index: entry.tile, symbol, layer, values: &values };
                    self.ahead_shapes.clear();
                    let Some(found) = collision_shapes(&mut self.ahead_shapes, &mut self.ahead_paths, &place) else {
                        // Gone from view by then: nothing to meet. Still in view, it no longer fits its line.
                        let [x, y] = project(&transform, tile.tile, symbol.anchor).unwrap_or([f64::NAN; 2]);
                        if arriving && x >= area[0] && y >= area[1] && x <= area[2] && y <= area[3] {
                            late.insert(entry.id);
                        }
                        continue;
                    };
                    let mut boxes = Vec::new();
                    let mut circles: &[CollisionCircle] = &[];
                    if icon && let Some(b) = found.icon {
                        boxes.push(b);
                    }
                    if text {
                        match &found.text {
                            Some(TextShape::Boxes(range)) => {
                                let variant = self.placement.variant(entry.id).unwrap_or(0);
                                boxes.extend(self.ahead_shapes.boxes[range.clone()].get(variant).copied());
                            }
                            Some(TextShape::Circles(range)) => circles = &self.ahead_shapes.circles[range.clone()],
                            None => {}
                        }
                    }
                    let grid = &mut self.ahead_grid;
                    if arriving
                        && !layer.allow_overlap
                        && (boxes.iter().any(|b| grid.hits_box(b)) || circles.iter().any(|c| grid.hits_circle(c)))
                    {
                        late.insert(entry.id);
                        continue;
                    }
                    if !layer.ignore_placement {
                        boxes.iter().for_each(|b| grid.insert_box(b));
                        circles.iter().for_each(|c| grid.insert_circle(c));
                    }
                }
            }
        }
        self.waiting.extend(late.into_iter().map(|id| (id, now + WAIT_NS)));
    }

    /// The frame's quads: every symbol the last pass placed or is fading out, at the current camera.
    fn draw(&mut self, input: &FrameInput<'_>, tiles: &[DrawnTile<'_>], layers: &Layers<'_>) {
        self.quads.clear();
        self.boxes.clear();
        self.batches.clear();
        self.cuts.clear();
        self.sorted.clear();
        self.sorted_boxes.clear();
        self.paths.clear();
        let by_key: FxHashMap<TileKey, usize> = tiles.iter().enumerate().map(|(i, t)| (t.key(), i)).collect();
        let mut blends = Blends::default();
        let mut seen_flips: FxHashMap<u32, bool> = FxHashMap::default();
        for drawn in &self.drawn {
            let Some(&tile_index) = by_key.get(&drawn.key()) else { continue };
            let tile = &tiles[tile_index];
            let opacity = self.placement.opacity(drawn.id, input.now_ns);
            if opacity.is_hidden() {
                continue;
            }
            let symbols = tile.symbols();
            let Some(symbol) = symbols.symbols.get(drawn.symbol as usize) else { continue };
            let Some(layer) = layers.get(symbol.layer) else { continue };
            let values = layer.values(tile.values(), symbol.values, tile.eval_zoom, &mut blends, input);
            let Some(anchor) = project(input.transform, tile.tile, symbol.anchor) else { continue };
            let order = u64::from(layer.order) << 1;
            let mut out = Output { sorted: &mut self.sorted, boxes: &mut self.sorted_boxes };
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
                        draw_straight_text(
                            &mut out,
                            order | 1,
                            anchor,
                            0.0,
                            symbol.slant,
                            glyphs,
                            bounds,
                            &values,
                            opacity,
                        );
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
                                &mut self.stretch,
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
        let mut out = Output { sorted: &mut self.sorted, boxes: &mut self.sorted_boxes };
        self.markers.draw(&mut out, input.transform, input.icons, &input.markers, &self.placement, input.now_ns);

        // The cuts, where labels below must be drawn before what comes next: each layer of another kind, and each
        // symbol layer with text backgrounds (drawn before every glyph of their section), with symbol layers below
        // it since the cut before.
        self.cut_layers.clear();
        let mut labels_below = false;
        for layer in &input.style.layers {
            let boxed = matches!(layer.draw, DrawKind::Symbol { .. })
                && layers.get(layer.key).is_some_and(|l| l.symbol.paint.text_background.is_some());
            if labels_below && (boxed || !matches!(layer.draw, DrawKind::Symbol { .. })) {
                self.cut_layers.push(layer.index);
                labels_below = false;
            }
            labels_below |= matches!(layer.draw, DrawKind::Symbol { .. });
        }
        // Which section a quad or box of `order` is in: how many cuts are at or below its layer (a boxed layer's own
        // labels come after its cut). Markers come after them all.
        let cuts = &self.cut_layers;
        let section = |order: u64| {
            if order >= MARKER_ORDER { cuts.len() } else { cuts.partition_point(|&cut| u64::from(cut) <= order >> 1) }
        };
        // Boxes bottom to top by layer, keeping the order.
        self.sorted_boxes.sort_by_key(|(order, _)| *order);
        for (i, &layer) in cuts.iter().enumerate() {
            let boxes = self.sorted_boxes.partition_point(|(order, _)| section(*order) <= i);
            self.cuts.push(LabelCut { layer, boxes, batches: 0 });
        }
        self.boxes.extend(self.sorted_boxes.drain(..).map(|(_, b)| b));

        // Bottom to top by layer, icons below text; within that, by page, keeping the order. The labels after a cut
        // start a batch, and the markers' batches start afresh, above the puck.
        self.sorted.sort_by_key(|(order, page, _)| (*order, page_rank(*page)));
        self.below_puck = usize::MAX;
        let mut current = 0;
        for (order, page, quad) in self.sorted.drain(..) {
            let index = self.quads.len() as u32;
            let now = section(order);
            let crossed = now != current;
            while current < now {
                self.cuts[current].batches = self.batches.len();
                current += 1;
            }
            // The first marker's quad starts the batches above the puck.
            let first_above = order >= MARKER_ORDER && self.below_puck == usize::MAX;
            if first_above {
                self.below_puck = self.batches.len();
            }
            match self.batches.last_mut() {
                Some(batch) if !first_above && !crossed && batch.atlas == page && batch.instances.end == index => {
                    batch.instances.end += 1;
                }
                _ => self.batches.push(QuadBatch { atlas: page, instances: index..index + 1 }),
            }
            self.quads.push(quad);
        }
        for cut in &mut self.cuts[current..] {
            cut.batches = self.batches.len();
        }
        self.below_puck = self.below_puck.min(self.batches.len());
        match input.puck {
            Some(frame) => puck::draw(&mut self.puck_parts, input.transform, input.icons, frame),
            None => self.puck_parts.clear(),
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
#[derive(Clone)]
struct Entry {
    /// The camera is leaving its layer's zoom range: it goes soon anyway, so it yields to every label that stays.
    leaving: bool,
    /// Its layer's position in the style.
    layer: u32,
    sort_key: f32,
    placed_since: u64,
    id: u32,
    /// Breaks ties between labels otherwise equal (see [`tie`]).
    tie: u32,
    zoom_distance: u8,
    tile: u32,
    symbol: u32,
    /// Its collision shapes at the pass's camera.
    shapes: EntryShapes,
}

/// Ranks labels otherwise equal, the same way whatever order their tiles came in: the feature's order in its tile
/// first (MapLibre GL places a layer's symbols in feature order, and tile producers often order features by
/// importance), then a number from what the label shows and where it is on the map. (Cross-tile ids count up as tiles
/// come, so they would rank labels by their tiles' arrival.)
fn tie(tile: WrappedTileId, symbol: &level_core::symbol::Symbol) -> u32 {
    let feature = u16::try_from(symbol.feature).unwrap_or(u16::MAX);
    let size = tile.id.mercator_size();
    let origin = tile.mercator_origin();
    // To about a centimetre on the ground.
    let world =
        |origin: f64, v: f32| ((origin + f64::from(v) * size / f64::from(EXTENT)) * f64::from(1u32 << 31)) as i64;
    let mut hasher = rustc_hash::FxHasher::default();
    hasher.write_u32(symbol.layer);
    hasher.write_u64(symbol.key);
    hasher.write_i64(world(origin.x, symbol.anchor[0]));
    hasher.write_i64(world(origin.y, symbol.anchor[1]));
    // The high bits: Fx mixes upwards.
    (u32::from(feature) << 16) | (hasher.finish() >> 48) as u32
}

impl Entry {
    /// The placement order as one number, smallest first: staying before [leaving](Self::leaving), topmost layer, sort
    /// key, placed longest (the pass it was placed since; one placed since pass 2³² or later ranks as never placed,
    /// which takes over two years of passes at 60 Hz), [tie](Self::tie), and the tile's distance from the view's zoom.
    fn priority(&self) -> u128 {
        let layer = u16::MAX - u16::try_from(self.layer).unwrap_or(u16::MAX);
        // `f32::total_cmp`'s order as unsigned bits.
        let bits = self.sort_key.to_bits();
        let sort_key = if bits >> 31 == 1 { !bits } else { bits | 1 << 31 };
        let since = u32::try_from(self.placed_since).unwrap_or(u32::MAX);
        (u128::from(self.leaving) << 120)
            | (u128::from(layer) << 104)
            | (u128::from(sort_key) << 72)
            | (u128::from(since) << 40)
            | (u128::from(self.tie) << 8)
            | u128::from(self.zoom_distance)
    }
}

#[derive(Clone)]
struct EntryShapes {
    text: Option<TextShape>,
    icon: Option<CollisionBox>,
}

#[derive(Clone)]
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

    /// How far a symbol's shapes (here) reach from its anchor, in px.
    fn reach(&self, shapes: &EntryShapes, [x, y]: [f64; 2]) -> f64 {
        let from = |p: [f32; 2]| (f64::from(p[0]) - x).hypot(f64::from(p[1]) - y);
        let corners = |b: &CollisionBox| {
            [[b.min[0], b.min[1]], [b.max[0], b.min[1]], [b.min[0], b.max[1]], [b.max[0], b.max[1]]]
                .into_iter()
                .map(from)
                .fold(0.0, f64::max)
        };
        let text = match &shapes.text {
            Some(TextShape::Boxes(range)) => self.boxes[range.clone()].iter().map(corners).fold(0.0, f64::max),
            Some(TextShape::Circles(range)) => {
                self.circles[range.clone()].iter().map(|c| from(c.center) + f64::from(c.radius)).fold(0.0, f64::max)
            }
            None => 0.0,
        };
        text.max(shapes.icon.as_ref().map_or(0.0, corners))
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

/// Walks `path` from `anchor` (on segment `segment`), forward or backward, calling `at` with the point each of
/// `distances` px (ascending) along it. False if the path ends before the last one.
fn walk(
    path: &[[f64; 2]],
    segment: usize,
    anchor: [f64; 2],
    forward: bool,
    distances: impl Iterator<Item = f64>,
    mut at: impl FnMut([f64; 2]),
) -> bool {
    // The vertex the walk heads for.
    let mut next = if forward { segment + 1 } else { segment.min(path.len().saturating_sub(2)) };
    let mut from = anchor;
    let mut travelled = 0.0;
    for distance in distances {
        loop {
            let Some(&to) = path.get(next) else { return false };
            let length = (to[0] - from[0]).hypot(to[1] - from[1]);
            if length > 0.0 && travelled + length >= distance {
                let t = (distance - travelled) / length;
                at([from[0] + (to[0] - from[0]) * t, from[1] + (to[1] - from[1]) * t]);
                break;
            }
            travelled += length;
            from = to;
            if forward {
                next += 1;
            } else if let Some(previous) = next.checked_sub(1) {
                next = previous;
            } else {
                return false;
            }
        }
    }
    true
}

/// One symbol to find collision shapes for.
struct Place<'p, 'a> {
    input: &'p FrameInput<'a>,
    /// Where shapes can be placed: the viewport grown by placement's margin, `[min_x, min_y, max_x, max_y]`.
    area: [f64; 4],
    tile: &'p DrawnTile<'a>,
    tile_index: u32,
    symbol: &'p level_core::symbol::Symbol,
    layer: &'p LayerFrame<'a>,
    values: &'p Values,
}

/// Collision shapes of one symbol at the current camera, in logical px, or `None` if it can't be shown (or is so far
/// beyond the placement area that none of it could be placed).
fn collision_shapes(shapes: &mut Shapes, paths: &mut PathCache, place: &Place<'_, '_>) -> Option<EntryShapes> {
    let Place { input, area, tile, tile_index, symbol, layer, values } = *place;
    let transform = input.transform;
    let anchor = project(transform, tile.tile, symbol.anchor)?;
    let symbols = tile.symbols();
    let padding = f64::from(values.padding);
    let size = f64::from(values.text_size);
    let icon_entry = symbol.icon.as_ref().and_then(|icon| Some((icon, input.icons.get(icon.id)?)));
    let icon_bounds = icon_entry.map(|(icon, entry)| icon_bounds(icon, &entry, f64::from(values.icon_size)));
    let line = match &symbol.line {
        Some(line) => {
            // A line label reaches no further from its anchor than half its length (it runs along the line), nor
            // its icon further than its box's far corner: past that beyond the area, its line needn't be projected.
            let text_reach = match &symbol.text {
                Some(SymbolText::Line { width_em, .. }) => f64::from(*width_em) * size / 2.0 + size,
                _ => 0.0,
            };
            let icon_reach = icon_bounds.map_or(0.0, |b| b[0].abs().max(b[2].abs()).hypot(b[1].abs().max(b[3].abs())));
            let reach = text_reach.max(icon_reach) + padding;
            let [x, y] = anchor;
            if x < area[0] - reach || y < area[1] - reach || x > area[2] + reach || y > area[3] + reach {
                return None;
            }
            Some((paths.project(transform, tile_index, tile, line.path.clone())?, line.segment as usize))
        }
        None => None,
    };
    let base_angle = match (&line, layer.map_aligned) {
        (Some((path, segment)), true) => segment_angle(path, *segment),
        (None, true) => -transform.camera().bearing.to_radians(),
        _ => 0.0,
    };
    let icon = icon_entry.zip(icon_bounds).map(|((icon, _), bounds)| {
        let angle = base_angle + f64::from(icon.rotate).to_radians();
        turned_box(bounds, angle, padding, anchor)
    });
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
            shapes.boxes.push(turned_box(
                [x0 - extra[0], y0 - extra[1], x1 + extra[0], y1 + extra[1]],
                0.0,
                padding,
                anchor,
            ));
            Some(TextShape::Boxes(start..shapes.boxes.len()))
        }
        Some(SymbolText::Line { width_em, .. }) => {
            let (path, segment) = line?;
            let half = f64::from(*width_em) * size / 2.0;
            let radius = size / 2.0 + padding;
            let start = shapes.circles.len();
            let steps = ((2.0 * half) / (radius * CIRCLE_SPACING)).ceil().max(1.0) as usize;
            let at = |step: usize| -half + 2.0 * half * step as f64 / steps as f64;
            // Circles from the anchor out: backwards to the label's start (then put in order), then forwards to its
            // end, each way in one walk along the line. A label running off its projected line can't be shown.
            let circle = |p: [f64; 2]| CollisionCircle::new([p[0] as f32, p[1] as f32], radius as f32);
            let first_ahead = (0..=steps).find(|&step| at(step) >= 0.0).unwrap_or(steps + 1);
            let behind = (0..first_ahead).rev().map(|step| -at(step));
            if !walk(path, segment, anchor, false, behind, |p| shapes.circles.push(circle(p))) {
                shapes.circles.truncate(start);
                return None;
            }
            shapes.circles[start..].reverse();
            if !walk(path, segment, anchor, true, (first_ahead..=steps).map(at), |p| shapes.circles.push(circle(p))) {
                shapes.circles.truncate(start);
                return None;
            }
            Some(TextShape::Circles(start..shapes.circles.len()))
        }
        None => None,
    };
    // Nothing to place, or all of it beyond the area (placement would find the same, after sorting it).
    let beyond = |b: &CollisionBox| {
        f64::from(b.max[0]) < area[0]
            || f64::from(b.max[1]) < area[1]
            || f64::from(b.min[0]) > area[2]
            || f64::from(b.min[1]) > area[3]
    };
    let text_beyond = match &text {
        Some(TextShape::Boxes(range)) => shapes.boxes[range.clone()].iter().all(beyond),
        Some(TextShape::Circles(range)) => shapes.circles[range.clone()].iter().all(|c| beyond(&c.bounds())),
        None => true,
    };
    if text_beyond && icon.as_ref().is_none_or(beyond) {
        match text {
            Some(TextShape::Boxes(range)) => shapes.boxes.truncate(range.start),
            Some(TextShape::Circles(range)) => shapes.circles.truncate(range.start),
            None => {}
        }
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
    /// Boxes, with their order (as quads'), drawn below every glyph and icon of their section.
    boxes: &'a mut Vec<(u64, BoxInstance)>,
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
        out.boxes.push((
            order,
            BoxInstance {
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
            },
        ));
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

/// The stretch of a projected line around an anchor, for finding points by their distance from it: the vertices from
/// `reach` before the anchor (or further) to `reach` past it, with the anchor, each with its signed distance along the
/// line (ascending), and at least one segment each way. Zero-length segments are left out. False if the line ends
/// sooner either way.
fn stretch(path: &[[f64; 2]], segment: usize, anchor: [f64; 2], reach: f64, out: &mut Vec<([f64; 2], f64)>) -> bool {
    out.clear();
    // Backwards from the anchor (reversed below), then forwards.
    let mut from = anchor;
    let mut travelled = 0.0;
    let mut next = Some(segment.min(path.len().saturating_sub(2)));
    while travelled < reach || travelled == 0.0 {
        let Some(&to) = next.and_then(|i| path.get(i)) else { return false };
        let length = (to[0] - from[0]).hypot(to[1] - from[1]);
        if length > 0.0 {
            travelled += length;
            out.push((to, -travelled));
            from = to;
        }
        next = next.and_then(|i| i.checked_sub(1));
    }
    out.reverse();
    out.push((anchor, 0.0));
    (from, travelled) = (anchor, 0.0);
    let mut next = segment + 1;
    while travelled < reach || travelled == 0.0 {
        let Some(&to) = path.get(next) else { return false };
        let length = (to[0] - from[0]).hypot(to[1] - from[1]);
        if length > 0.0 {
            travelled += length;
            out.push((to, travelled));
            from = to;
        }
        next += 1;
    }
    true
}

/// The point `distance` along a [`stretch`] from its anchor, and the line's forward direction there (a unit vector).
fn stretch_at(stretch: &[([f64; 2], f64)], distance: f64) -> ([f64; 2], [f64; 2]) {
    // The segment holding the distance (clamped to the stretch, which covers every distance asked for).
    let i = stretch.partition_point(|&(_, d)| d <= distance).clamp(1, stretch.len() - 1);
    let ((a, da), (b, db)) = (stretch[i - 1], stretch[i]);
    let length = db - da;
    let dir = [(b[0] - a[0]) / length, (b[1] - a[1]) / length];
    let t = distance - da;
    ([a[0] + dir[0] * t, a[1] + dir[1] * t], dir)
}

/// Draws a line label's glyphs along its projected line, turned over if it would read upside down (with
/// hysteresis: `flipped` is how it was drawn last frame). Returns how it was drawn, or `None` if it doesn't fit on the
/// line on screen. `scratch` holds the line's stretch.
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
    scratch: &mut Vec<([f64; 2], f64)>,
) -> Option<bool> {
    let size = f64::from(values.text_size);
    let half = f64::from(text.width_em) * size / 2.0;
    // Glyph centres: across the line (y), and along it from the anchor (x).
    let center = |glyph: &level_core::symbol::SymbolGlyph| {
        let r = glyph.rect_em.map(|v| f64::from(v) * size);
        ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0)
    };
    let reach = glyphs.iter().filter(|g| !g.atlas.is_empty()).fold(half, |reach, g| reach.max(center(g).0.abs()));
    if !stretch(text.path, text.segment, text.anchor, reach, scratch) {
        return None;
    }
    // Which way the label reads on screen: from its start to its end.
    let (start, _) = stretch_at(scratch, -half);
    let (end, _) = stretch_at(scratch, half);
    let direction = (end[1] - start[1]).atan2(end[0] - start[0]).abs();
    let limit = if flipped { FRAC_PI_2 - UPRIGHT_HYSTERESIS } else { FRAC_PI_2 + UPRIGHT_HYSTERESIS };
    let flip = direction > limit;
    for glyph in glyphs {
        if glyph.atlas.is_empty() {
            continue;
        }
        let (x, y) = center(glyph);
        // Turned over, the label runs backwards along the line and its glyphs are upside down relative to it.
        let (point, dir) = stretch_at(scratch, if flip { -x } else { x });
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

/// The style's symbol layers this frame, by layer key (what tiles label their symbols with).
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
            if !matches!(compiled.draw, DrawKind::Symbol { .. }) {
                continue;
            }
            let Some(style_layer) = document.layers().get(compiled.index as usize) else { continue };
            let LayerKind::Symbol(symbol) = &style_layer.kind else { continue };
            let mut frame = LayerFrame::new(symbol, &cx, zoom);
            frame.order = compiled.index;
            frame.range = compiled.min_zoom..compiled.max_zoom;
            frame.in_range = frame.range.contains(&zoom);
            // Paint just edited blends from the old values.
            if let Some(fade) = input.style.fade(compiled.key) {
                let values = |layer: &Layer| match &layer.kind {
                    LayerKind::Symbol(symbol) => Some(LayerFrame::new(symbol, &cx, zoom).shared),
                    _ => None,
                };
                let lerp = |a: &Option<Values>, b: &Option<Values>, t: f32| match (a, b) {
                    (Some(a), Some(b)) => Some(a.lerp(b, t)),
                    _ => b.clone(),
                };
                if let Some(from) = fade.from.blend(&values, &lerp) {
                    frame.shared = from.lerp(&frame.shared, fade.t);
                }
            }
            layers.insert(compiled.key, frame);
        }
        Self { layers }
    }

    /// A layer, to draw what it has placed or is fading out.
    fn get(&self, layer: u32) -> Option<&LayerFrame<'s>> {
        self.layers.get(&layer)
    }

    /// A layer shown at this zoom, whose symbols are placed.
    fn placeable(&self, layer: u32) -> Option<&LayerFrame<'s>> {
        self.layers.get(&layer).filter(|l| l.in_range)
    }
}

/// A symbol layer's values this frame, where they're the same for every feature.
struct LayerFrame<'s> {
    symbol: &'s SymbolLayer,
    /// Its position in the style: layers higher up place their labels first, and draw them on top.
    order: u32,
    /// The zooms it is shown at.
    range: std::ops::Range<f64>,
    /// The zoom is in the layer's range: its symbols are placed. Outside it, those drawn fade out.
    in_range: bool,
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

impl Values {
    /// Part way from these values to `to` (`t` 0–1): numbers blend linearly, colours in sRGB. A text background
    /// coming or going switches half way.
    fn lerp(&self, to: &Values, t: f32) -> Values {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        let mix4 = |a: [f32; 4], b: [f32; 4]| std::array::from_fn(|i| mix(a[i], b[i]));
        let mix2 = |a: [f32; 2], b: [f32; 2]| [mix(a[0], b[0]), mix(a[1], b[1])];
        let background = match (&self.background, &to.background) {
            (Some(a), Some(b)) => Some(Background {
                color: mix4(a.color, b.color),
                padding: mix2(a.padding, b.padding),
                radius: mix(a.radius, b.radius),
                shadow: match (a.shadow, b.shadow) {
                    (Some(sa), Some(sb)) => Some(BoxShadow {
                        color: mix4(sa.color, sb.color),
                        blur: mix(sa.blur, sb.blur),
                        offset: mix2(sa.offset, sb.offset),
                    }),
                    _ if t < 0.5 => a.shadow,
                    _ => b.shadow,
                },
            }),
            _ if t < 0.5 => self.background.clone(),
            _ => to.background.clone(),
        };
        Values {
            text_size: mix(self.text_size, to.text_size),
            text_color: mix4(self.text_color, to.text_color),
            text_opacity: mix(self.text_opacity, to.text_opacity),
            halo_color: mix4(self.halo_color, to.halo_color),
            halo_width: mix(self.halo_width, to.halo_width),
            halo_blur: mix(self.halo_blur, to.halo_blur),
            icon_size: mix(self.icon_size, to.icon_size),
            icon_color: mix4(self.icon_color, to.icon_color),
            icon_opacity: mix(self.icon_opacity, to.icon_opacity),
            padding: mix(self.padding, to.padding),
            background,
        }
    }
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
            order: 0,
            range: f64::NEG_INFINITY..f64::INFINITY,
            in_range: true,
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
        feature_values: &[SymbolFeatureValues],
        values: Option<u32>,
        eval_zoom: u8,
        blends: &mut Blends,
        input: &FrameInput<'_>,
    ) -> Values {
        let Some(feature) = values.and_then(|i| feature_values.get(i as usize)) else { return self.shared.clone() };
        let t = blends.get(self, eval_zoom);
        let colors = input.palette;
        let mut out = self.shared.clone();
        let mix = |samples: [f32; 2], t: f32| samples[0] + (samples[1] - samples[0]) * t;
        let mix_color = |samples: [PaletteColor; 2], t: f32| {
            let [a, b] = samples.map(|c| c.resolve(colors));
            a.lerp(b, t).to_array()
        };
        let FeatureT {
            text_size,
            text_color,
            text_opacity,
            halo_color,
            halo_width,
            halo_blur,
            icon_size,
            icon_color,
            icon_opacity,
            background_color,
            background_radius,
            shadow_color,
            shadow_blur,
            shadow_offset,
        } = t;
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
                    shadow.offset =
                        [mix([lower[0], upper[0]], shadow_offset), mix([lower[1], upper[1]], shadow_offset)];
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
    if class.varies_per_feature() && class.depends_on_zoom() {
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
