//! Symbols: where a tile's labels go and what they show, built on a worker with the tile's other buckets (see
//! [`bucket`](crate::bucket)).
//!
//! For every feature a symbol layer shows, the builder finds its **anchors** the way MapLibre does:
//! - `point` placement: every point of a point feature, the first vertex of each line, and each polygon's pole of
//!   inaccessibility (the interior point farthest from its edges, found to 16 tile units);
//! - `line` placement: points along each line (and polygon ring) every `spacing` dp, where the label fits on the line
//!   and bends no more than `max_angle` within any 1 em of it. The first sits half a label plus 2 em from the start of a
//!   line that starts in the tile, or half the spacing into a line that comes from outside it. A line too short for
//!   that gets one label in its middle, if the label fits there. An over-zoomed tile keeps the anchors it had one zoom
//!   level down and adds more between them (see `Lattice`), so line labels don't jump as the map zooms in;
//! - `line_center` placement: the middle of each line, if the label fits there.
//!
//! Only anchors inside the tile are kept, so a label near an edge that both neighbouring tiles see (in their buffers)
//! belongs to one of them.
//!
//! The text is shaped and laid out once per feature, in em: point labels with balanced line breaking, once for each
//! anchor they may take (`text_variable_anchors`, each with its own justification when `text_justify` is `auto`);
//! line labels along a straight baseline, bent along the projected line every frame. Their glyphs go into the shared
//! [`GlyphAtlas`]: looked up under the lock, rasterised outside it, then inserted, and pinned while the tile lives
//! ([`GlyphPins`]).
//!
//! What the runtime can't evaluate later is evaluated here: everything that depends on the feature. Sizes and paint
//! that depend on both zoom and feature are sampled at the zoom stops of the tile's range, like line paint
//! (`docs/STYLE.md` §10); the rest is evaluated per frame. Colours that pick a palette token are kept as the token and
//! resolved per frame, so they follow theme switches; colours computed from tokens are baked (see
//! [`BuildSpec::bakes_palette`]).

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::hash::Hasher;
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard};

use level_mvt::{GeomType, Geometry};
use level_style::{
    Anchor as StyleAnchor, Color, EvalClass, EvalContext, Expression, FeatureAccess, Palette, PaletteColor, PaletteUse,
    Property, PropertyType, StateAccess, SymbolLayer, SymbolPlacement, TextJustify, TextTransform as StyleTransform,
};
use level_text::{
    Anchor, AtlasEntry, FontId, FontLibrary, GlyphAtlas, GlyphBitmap, GlyphKey, GlyphRasterizer, IconAtlas, IconId,
    Justify, LineLabelShape, PointLayoutOptions, SDF_PX_PER_EM, ShapeOptions, Shaper, TextLayout, TextTransform,
    builtin,
};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};

use crate::bucket::{BuildSpec, Builder, EXTENT, LayerBuild, MvtFeature, Sampler, TileBuckets, per_feature};
use crate::state::StateTable;

/// Logical px across a tile shown at its own zoom.
pub const TILE_PX: f64 = 512.0;
/// How exactly polygon label points are found, in tile units (MapLibre's precision).
const POLE_PRECISION: f64 = 16.0;
/// On a line that starts in the tile, the first label starts this far (em) past half its length from the line's start.
const LINE_START_EM: f64 = 2.0;

/// What a symbol layer builds: its properties, and the fonts its text tries.
#[derive(Clone, Debug)]
pub struct SymbolBuild {
    /// The style layer's symbol properties.
    pub symbol: SymbolLayer,
    /// Font names tried in order: the layer's `font` stack from the style's `fonts`, or the `default` stack. Fonts the
    /// engine doesn't have are skipped; when none is left, the built-in Noto Sans Regular is used.
    pub fonts: Vec<String>,
}

/// One of a symbol layer's properties, as the build sees it.
struct PropertyInfo<'a> {
    expression: Option<&'a Expression>,
    class: EvalClass,
    /// How it uses the palette; values other than colours that read it count as computing with it.
    palette: PaletteUse,
    /// Sampled per feature at the tile range's two zoom stops when it depends on the feature (sizes and paint), rather
    /// than evaluated once at the tile's zoom.
    sampled: bool,
}

fn info<T: PropertyType>(property: &Property<T>, sampled: bool) -> PropertyInfo<'_> {
    let palette = if property.uses_palette() { PaletteUse::Compute } else { PaletteUse::None };
    PropertyInfo { expression: property.expression(), class: property.class(), palette, sampled }
}

fn color_info(property: &Property<Color>) -> PropertyInfo<'_> {
    PropertyInfo { palette: property.palette_use(), ..info(property, true) }
}

impl SymbolBuild {
    /// Every property the layer has.
    fn properties(&self) -> Vec<PropertyInfo<'_>> {
        let (layout, paint) = (&self.symbol.layout, &self.symbol.paint);
        let mut out = vec![
            info(&layout.spacing, false),
            info(&layout.max_angle, false),
            info(&layout.padding, false),
            info(&layout.text_size, true),
            info(&layout.text_transform, false),
            info(&layout.text_max_width, false),
            info(&layout.text_line_height, false),
            info(&layout.text_letter_spacing, false),
            info(&layout.text_anchor, false),
            info(&layout.text_offset, false),
            info(&layout.text_justify, false),
            info(&layout.text_slant, false),
            info(&layout.icon_size, true),
            info(&layout.icon_anchor, false),
            info(&layout.icon_offset, false),
            info(&layout.icon_rotate, false),
            color_info(&paint.text_color),
            info(&paint.text_opacity, true),
            color_info(&paint.halo_color),
            info(&paint.halo_width, true),
            info(&paint.halo_blur, true),
            color_info(&paint.icon_color),
            info(&paint.icon_opacity, true),
        ];
        out.extend(layout.sort_key.iter().map(|p| info(p, false)));
        out.extend(layout.text.iter().map(|p| info(p, false)));
        out.extend(layout.icon.iter().map(|p| info(p, false)));
        if let Some(background) = &paint.text_background {
            out.extend([
                color_info(&background.color),
                info(&background.padding, false),
                info(&background.radius, true),
            ]);
            if let Some(shadow) = &background.shadow {
                out.extend([color_info(&shadow.color), info(&shadow.blur, true), info(&shadow.offset, true)]);
            }
        }
        out
    }

    /// Calls `f` with every expression the layer evaluates (for the MVT key lookup table).
    pub(crate) fn expressions(&self, f: &mut dyn FnMut(Option<&Expression>)) {
        for property in self.properties() {
            f(property.expression);
        }
    }

    /// Whether some per-feature size or paint also depends on zoom (its two zoom samples are blended per frame).
    pub fn samples_zoom(&self) -> bool {
        self.properties().iter().any(|p| p.sampled && per_feature(p.class) && p.class.depends_on_zoom())
    }

    /// Whether some paint reads feature state.
    pub fn reads_state(&self) -> bool {
        self.properties().iter().any(|p| p.class.depends_on_state())
    }

    /// A feature's per-feature sizes and paint with `state`, as a tile built at evaluation zoom `zoom` stores them
    /// ([`TileSymbols::values`]): what its labels show once its state changes. `None` when the layer has none.
    pub fn feature_values(
        &self,
        feature: &dyn FeatureAccess,
        state: Option<&dyn StateAccess>,
        zoom: f64,
        palette: &Palette,
    ) -> Option<SymbolFeatureValues> {
        let samplers = ValueSamplers::new(&self.symbol, zoom);
        if samplers.is_empty() {
            return None;
        }
        let cx = crate::bucket::feature_context(palette, zoom, feature, state);
        Some(samplers.values(palette, &cx, feature, state))
    }

    /// Whether something built depends on the palette's colours. Per-feature colours that pick a token keep the token
    /// (resolved per frame), and values that don't depend on the feature are evaluated per frame, so only per-feature
    /// values computed with tokens do.
    pub(crate) fn bakes_palette(&self) -> bool {
        self.properties().iter().any(|p| per_feature(p.class) && p.palette == PaletteUse::Compute)
    }

    /// Whether the text depends on the map language (`localized_name()`).
    pub fn uses_language(&self) -> bool {
        self.symbol.layout.text.as_ref().is_some_and(Property::uses_language)
    }

    /// Whether the layer shows icons, so its tiles are laid out again when icons change.
    pub fn uses_icons(&self) -> bool {
        self.symbol.layout.icon.is_some()
    }
}

/// Engine-wide resources symbol layers build with, shared by every worker.
pub struct SymbolResources {
    /// The fonts.
    pub fonts: Arc<FontLibrary>,
    /// Glyph SDFs, shared with the GPU thread, which uploads them and advances its epoch.
    pub glyphs: Arc<Mutex<GlyphAtlas>>,
    /// The icons the app registered, shared with the GPU thread, which uploads them.
    pub icons: Arc<Mutex<IconAtlas>>,
}

impl SymbolResources {
    /// Resources with `fonts` and empty atlases.
    pub fn new(fonts: Arc<FontLibrary>) -> Self {
        Self { fonts, glyphs: Arc::default(), icons: Arc::default() }
    }
}

impl std::fmt::Debug for SymbolResources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SymbolResources").field("fonts", &self.fonts.len()).finish_non_exhaustive()
    }
}

/// Locks a mutex shared with other threads, whatever a panicking thread left it in: the atlases hold no invariant a
/// panic can break mid-way.
pub fn lock_atlas<T>(atlas: &Mutex<T>) -> MutexGuard<'_, T> {
    atlas.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A tile's symbols: one per anchor, with their text laid out.
#[derive(Debug, Default)]
pub struct TileSymbols {
    /// By layer, then feature order within the tile.
    pub symbols: Vec<Symbol>,
    /// The glyphs of every text, in the ranges [`TextVariant`] and [`SymbolText::Line`] give.
    pub glyphs: Vec<SymbolGlyph>,
    /// Point label layouts, in the ranges [`SymbolText::Point`] gives.
    pub variants: Vec<TextVariant>,
    /// The lines line labels follow, in tile units, in the ranges [`SymbolText::Line`] gives.
    pub paths: Vec<[f32; 2]>,
    /// Values of symbols whose layer has per-feature sizes or paint ([`Symbol::values`]).
    pub values: Vec<SymbolFeatureValues>,
    /// Keeps the glyphs in the atlas while the tile lives.
    pub pins: GlyphPins,
}

impl TileSymbols {
    /// Whether there is nothing to place.
    pub fn is_empty(&self) -> bool {
        self.symbols.is_empty()
    }

    /// These symbols with those of the style layers `layers` replaced by `patch`'s, a build of only those layers for
    /// the same tile (a runtime layout edit rebuilds one layer, not the tile). The result holds just what its symbols
    /// use, and pins the glyphs of both while it lives.
    pub fn replace_layers(&self, layers: &[u32], patch: &TileSymbols) -> TileSymbols {
        let mut out = TileSymbols::default();
        let mut copy = SymbolCopy::default();
        for symbol in self.symbols.iter().filter(|s| !layers.contains(&s.layer)) {
            copy.push(&mut out, self, symbol);
        }
        let mut copy = SymbolCopy::default();
        for symbol in &patch.symbols {
            copy.push(&mut out, patch, symbol);
        }
        // By layer again, keeping feature order within each.
        out.symbols.sort_by_key(|symbol| symbol.layer);
        out.pins = self.pins.union(&patch.pins);
        out
    }
}

/// Copies symbols from one [`TileSymbols`] into another, with what they refer to. Symbols of one feature share their
/// glyphs, paths and values, and still do in the copy.
#[derive(Default)]
struct SymbolCopy {
    glyphs: FxHashMap<(u32, u32), Range<u32>>,
    variants: FxHashMap<(u32, u32), Range<u32>>,
    paths: FxHashMap<(u32, u32), Range<u32>>,
    values: FxHashMap<u32, u32>,
}

impl SymbolCopy {
    fn push(&mut self, out: &mut TileSymbols, from: &TileSymbols, symbol: &Symbol) {
        let mut symbol = symbol.clone();
        if let Some(line) = &mut symbol.line {
            line.path = copy_range(&mut self.paths, &mut out.paths, &from.paths, &line.path);
        }
        match &mut symbol.text {
            Some(SymbolText::Point { variants }) => {
                let key = (variants.start, variants.end);
                *variants = match self.variants.get(&key) {
                    Some(range) => range.clone(),
                    None => {
                        let start = out.variants.len() as u32;
                        for variant in &from.variants[variants.start as usize..variants.end as usize] {
                            let glyphs = copy_range(&mut self.glyphs, &mut out.glyphs, &from.glyphs, &variant.glyphs);
                            out.variants.push(TextVariant { glyphs, ..variant.clone() });
                        }
                        let range = start..out.variants.len() as u32;
                        self.variants.insert(key, range.clone());
                        range
                    }
                };
            }
            Some(SymbolText::Line { glyphs, .. }) => {
                *glyphs = copy_range(&mut self.glyphs, &mut out.glyphs, &from.glyphs, glyphs);
            }
            None => {}
        }
        if let Some(index) = &mut symbol.values {
            *index = *self.values.entry(*index).or_insert_with(|| {
                out.values.push(from.values[*index as usize].clone());
                out.values.len() as u32 - 1
            });
        }
        out.symbols.push(symbol);
    }
}

/// Copies `range` of `from` to the end of `to`, once: the range in `to`.
fn copy_range<T: Clone>(
    copied: &mut FxHashMap<(u32, u32), Range<u32>>,
    to: &mut Vec<T>,
    from: &[T],
    range: &Range<u32>,
) -> Range<u32> {
    copied
        .entry((range.start, range.end))
        .or_insert_with(|| {
            let start = to.len() as u32;
            to.extend_from_slice(&from[range.start as usize..range.end as usize]);
            start..to.len() as u32
        })
        .clone()
}

/// One label at one anchor: text, an icon, or both.
#[derive(Clone, Debug, PartialEq)]
pub struct Symbol {
    /// The style layer's index.
    pub layer: u32,
    /// With the layer, identifies the label across tiles: a hash of its text and icon name.
    pub key: u64,
    /// Where it's anchored, in tile units.
    pub anchor: [f32; 2],
    /// Placement order within the layer (lower first): the feature's `sort_key`, or 0.
    pub sort_key: f32,
    /// The feature's position in its tile layer, which breaks ties.
    pub feature: u32,
    /// Synthetic italic: the slant in degrees.
    pub slant: f32,
    /// For symbols placed along a line (`line` and `line_center` placement): the line.
    pub line: Option<SymbolLine>,
    /// The text.
    pub text: Option<SymbolText>,
    /// The icon.
    pub icon: Option<SymbolIcon>,
    /// Per-feature sizes and paint ([`TileSymbols::values`]), when the layer has any.
    pub values: Option<u32>,
    /// The feature's id, when the layer's paint reads feature state and the feature has one: its values are worked
    /// out again with its state when that changes ([`SymbolBuild::feature_values`]).
    pub id: Option<u64>,
}

/// The line a symbol is placed along.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolLine {
    /// Its points ([`TileSymbols::paths`]), in tile units.
    pub path: Range<u32>,
    /// The anchor is on the segment from `path[segment]` to `path[segment + 1]`.
    pub segment: u32,
    /// The lowest zoom level the tile is laid out for whose labels include this one: its anchor is on that level's
    /// lattice (see `Lattice`) and every level's above. Laid out again for a zoom level below it, the tile no longer
    /// has this label, so a runtime zooming out can tell which labels are about to go. The tile's own zoom for
    /// `line_center` labels, which stay put.
    pub level: u8,
}

/// A symbol's text.
#[derive(Clone, Debug, PartialEq)]
pub enum SymbolText {
    /// A point label: a layout for each anchor it may take ([`TileSymbols::variants`]), in the order to try them.
    Point {
        /// The layouts.
        variants: Range<u32>,
    },
    /// A line label, centred on the anchor and bent along its [`Symbol::line`].
    Line {
        /// Its glyphs ([`TileSymbols::glyphs`]); their x runs along the line from the anchor, y across it (down is to
        /// the right of the line's direction).
        glyphs: Range<u32>,
        /// The text's length along the line.
        width_em: f32,
    },
}

/// A symbol's icon. Its texels are looked up each frame by id, so an icon replaced since the tile was built draws as
/// it is now (the engine rebuilds tiles whose icons changed, for their layout).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SymbolIcon {
    /// The icon.
    pub id: IconId,
    /// Its size in dp when the tile was built, before `icon_size`.
    pub size_dp: [f32; 2],
    /// The part of the icon on the anchor point.
    pub anchor: Anchor,
    /// Offset from the anchor `[x, y]`, dp, y down.
    pub offset_dp: [f32; 2],
    /// Rotation, degrees clockwise.
    pub rotate: f32,
}

/// A point label laid out for one anchor.
#[derive(Clone, Debug, PartialEq)]
pub struct TextVariant {
    /// The part of the text on the anchor point.
    pub anchor: Anchor,
    /// Its glyphs ([`TileSymbols::glyphs`]), relative to the anchor point, y down.
    pub glyphs: Range<u32>,
    /// The text's box `[min_x, min_y, max_x, max_y]` relative to the anchor point, for collision and backgrounds.
    pub bounds_em: [f32; 4],
}

/// A glyph's quad and where its SDF is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SymbolGlyph {
    /// The quad `[min_x, min_y, max_x, max_y]` in em, y down (see [`TextVariant::glyphs`] and [`SymbolText::Line`]).
    pub rect_em: [f32; 4],
    /// Its texels in the atlas ([`AtlasEntry::is_empty`] when it draws nothing, or didn't fit in the atlas).
    pub atlas: AtlasEntry,
}

/// A symbol's values that depend on its feature, besides its text and position. Sizes and paint are sampled at the zoom
/// stops of the tile's range (`[lower, upper]`, blended per frame); padding is evaluated at the tile's zoom. `None`
/// values are the same for every feature and are evaluated per frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SymbolFeatureValues {
    /// Text size, dp.
    pub text_size: Option<[f32; 2]>,
    /// Collision padding, dp.
    pub padding: Option<f32>,
    /// Text colour (a token picked as a whole stays a token).
    pub text_color: Option<[PaletteColor; 2]>,
    /// Text opacity.
    pub text_opacity: Option<[f32; 2]>,
    /// Halo colour.
    pub halo_color: Option<[PaletteColor; 2]>,
    /// Halo width, dp.
    pub halo_width: Option<[f32; 2]>,
    /// Halo blur, dp.
    pub halo_blur: Option<[f32; 2]>,
    /// Background box colour.
    pub background_color: Option<[PaletteColor; 2]>,
    /// Background box padding `[x, y]`, dp.
    pub background_padding: Option<[f32; 2]>,
    /// Background box corner radius, dp.
    pub background_radius: Option<[f32; 2]>,
    /// Background shadow colour.
    pub shadow_color: Option<[PaletteColor; 2]>,
    /// Background shadow blur, dp.
    pub shadow_blur: Option<[f32; 2]>,
    /// Background shadow offset `[x, y]`, dp.
    pub shadow_offset: Option<[[f32; 2]; 2]>,
    /// Icon scale.
    pub icon_size: Option<[f32; 2]>,
    /// Icon tint (SDF icons).
    pub icon_color: Option<[PaletteColor; 2]>,
    /// Icon opacity.
    pub icon_opacity: Option<[f32; 2]>,
}

/// Glyphs a tile pinned in the atlas: they stay put while it lives, and are unpinned when it's dropped.
#[derive(Default)]
pub struct GlyphPins {
    atlas: Option<Arc<Mutex<GlyphAtlas>>>,
    keys: Vec<GlyphKey>,
}

impl GlyphPins {
    /// The glyphs pinned.
    pub fn keys(&self) -> &[GlyphKey] {
        &self.keys
    }

    /// New pins on the glyphs of both, each glyph once.
    fn union(&self, other: &GlyphPins) -> GlyphPins {
        let Some(atlas) = self.atlas.clone().or_else(|| other.atlas.clone()) else { return GlyphPins::default() };
        let mut seen: FxHashSet<GlyphKey> = FxHashSet::default();
        let mut keys = Vec::with_capacity(self.keys.len() + other.keys.len());
        let mut locked = lock_atlas(&atlas);
        for &key in self.keys.iter().chain(&other.keys) {
            if seen.insert(key) && locked.pin(key) {
                keys.push(key);
            }
        }
        drop(locked);
        GlyphPins { atlas: Some(atlas), keys }
    }
}

impl std::fmt::Debug for GlyphPins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlyphPins").field("glyphs", &self.keys.len()).finish()
    }
}

impl Drop for GlyphPins {
    fn drop(&mut self) {
        if let Some(atlas) = &self.atlas {
            let mut atlas = lock_atlas(atlas);
            for &key in &self.keys {
                atlas.unpin(key);
            }
        }
    }
}

/// A glyph waiting for its atlas entry: where it goes in the output, and its origin (pen position on the baseline) in
/// em.
#[derive(Clone, Copy, Debug)]
struct PendingGlyph {
    index: u32,
    key: GlyphKey,
    origin_em: [f32; 2],
}

/// A place for a label, in tile units: its point, and for labels along a line, the segment it's on.
#[derive(Clone, Copy, Debug, PartialEq)]
struct LineAnchor {
    point: [f64; 2],
    segment: u32,
}

/// Reusable memory for building symbols. Part of the [`Builder`].
pub(crate) struct SymbolScratch {
    shaper: Shaper,
    rasterizer: GlyphRasterizer,
    layout: TextLayout,
    line_shape: LineLabelShape,
    pending: Vec<PendingGlyph>,
    anchors: Vec<LineAnchor>,
    /// Each anchor's level ([`SymbolLine::level`]).
    anchor_levels: Vec<u8>,
    /// A line label at each zoom level from the tile's up to the one laid out for, and a line's anchors at one.
    levels: Vec<LevelFit>,
    level_anchors: Vec<LineAnchor>,
    line: Vec<[f64; 2]>,
    /// Icon names looked up while building a layer: their id and size, if registered. Saves locking the icon atlas
    /// for every feature.
    icons: FxHashMap<String, Option<(IconId, [f32; 2])>>,
}

impl Default for SymbolScratch {
    fn default() -> Self {
        Self {
            shaper: Shaper::new(),
            rasterizer: GlyphRasterizer::new(),
            layout: TextLayout::new(),
            line_shape: LineLabelShape::new(),
            pending: Vec::new(),
            anchors: Vec::new(),
            anchor_levels: Vec::new(),
            levels: Vec::new(),
            level_anchors: Vec::new(),
            line: Vec::new(),
            icons: FxHashMap::default(),
        }
    }
}

impl SymbolScratch {
    /// The id and size of the icon named `name`, if it is registered. Either way, the atlas notes that tiles use the
    /// name, so they're rebuilt when it changes.
    fn icon(&mut self, atlas: &Mutex<IconAtlas>, name: &str) -> Option<(IconId, [f32; 2])> {
        if let Some(&found) = self.icons.get(name) {
            return found;
        }
        let found = {
            let (id, entry) = lock_atlas(atlas).lookup(name);
            entry.map(|entry| (id, entry.size_dp))
        };
        if found.is_none() {
            log::debug!("icon {name:?} is not registered");
        }
        self.icons.insert(name.to_owned(), found);
        found
    }
}

impl std::fmt::Debug for SymbolScratch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SymbolScratch").finish_non_exhaustive()
    }
}

/// The fonts `names` name in `library`, or the built-in Noto Sans Regular when none does.
fn font_stack(library: &FontLibrary, names: &[String]) -> Vec<FontId> {
    let stack = library.stack(names.iter().map(String::as_str));
    if stack.is_empty() { library.find(builtin::REGULAR).into_iter().collect() } else { stack }
}

fn text_anchor(anchor: StyleAnchor) -> Anchor {
    match anchor {
        StyleAnchor::Center => Anchor::Center,
        StyleAnchor::Left => Anchor::Left,
        StyleAnchor::Right => Anchor::Right,
        StyleAnchor::Top => Anchor::Top,
        StyleAnchor::Bottom => Anchor::Bottom,
        StyleAnchor::TopLeft => Anchor::TopLeft,
        StyleAnchor::TopRight => Anchor::TopRight,
        StyleAnchor::BottomLeft => Anchor::BottomLeft,
        StyleAnchor::BottomRight => Anchor::BottomRight,
    }
}

fn text_transform(transform: StyleTransform) -> TextTransform {
    match transform {
        StyleTransform::None => TextTransform::None,
        StyleTransform::Uppercase => TextTransform::Uppercase,
        StyleTransform::Lowercase => TextTransform::Lowercase,
    }
}

fn justify(justify: TextJustify) -> Justify {
    match justify {
        TextJustify::Auto => Justify::Auto,
        TextJustify::Left => Justify::Left,
        TextJustify::Center => Justify::Center,
        TextJustify::Right => Justify::Right,
    }
}

/// The property's per-feature samples at the tile range's zoom stops, if it depends on the feature.
fn feature_sampler<T: PropertyType>(property: &Property<T>, zoom: f64) -> Option<Sampler<'_, T>> {
    per_feature(property.class()).then(|| Sampler::new(property, zoom))
}

/// Samplers for a layer's per-feature sizes and paint.
struct ValueSamplers<'p> {
    text_size: Option<Sampler<'p, f64>>,
    padding: Option<&'p Property<f64>>,
    text_color: Option<Sampler<'p, Color>>,
    text_opacity: Option<Sampler<'p, f64>>,
    halo_color: Option<Sampler<'p, Color>>,
    halo_width: Option<Sampler<'p, f64>>,
    halo_blur: Option<Sampler<'p, f64>>,
    background_color: Option<Sampler<'p, Color>>,
    background_padding: Option<&'p Property<[f64; 2]>>,
    background_radius: Option<Sampler<'p, f64>>,
    shadow_color: Option<Sampler<'p, Color>>,
    shadow_blur: Option<Sampler<'p, f64>>,
    shadow_offset: Option<Sampler<'p, [f64; 2]>>,
    icon_size: Option<Sampler<'p, f64>>,
    icon_color: Option<Sampler<'p, Color>>,
    icon_opacity: Option<Sampler<'p, f64>>,
}

impl<'p> ValueSamplers<'p> {
    fn new(symbol: &'p SymbolLayer, zoom: f64) -> Self {
        let (layout, paint) = (&symbol.layout, &symbol.paint);
        let per_feature_number = |p: &'p Property<f64>| per_feature(p.class()).then_some(p);
        let background = paint.text_background.as_ref();
        let shadow = background.and_then(|b| b.shadow.as_ref());
        Self {
            text_size: feature_sampler(&layout.text_size, zoom),
            padding: per_feature_number(&layout.padding),
            text_color: feature_sampler(&paint.text_color, zoom),
            text_opacity: feature_sampler(&paint.text_opacity, zoom),
            halo_color: feature_sampler(&paint.halo_color, zoom),
            halo_width: feature_sampler(&paint.halo_width, zoom),
            halo_blur: feature_sampler(&paint.halo_blur, zoom),
            background_color: background.and_then(|b| feature_sampler(&b.color, zoom)),
            background_padding: background.map(|b| &b.padding).filter(|p| per_feature(p.class())),
            background_radius: background.and_then(|b| feature_sampler(&b.radius, zoom)),
            shadow_color: shadow.and_then(|s| feature_sampler(&s.color, zoom)),
            shadow_blur: shadow.and_then(|s| feature_sampler(&s.blur, zoom)),
            shadow_offset: shadow.and_then(|s| feature_sampler(&s.offset, zoom)),
            // Icon values only matter when there is an icon.
            icon_size: layout.icon.as_ref().and_then(|_| feature_sampler(&layout.icon_size, zoom)),
            icon_color: layout.icon.as_ref().and_then(|_| feature_sampler(&paint.icon_color, zoom)),
            icon_opacity: layout.icon.as_ref().and_then(|_| feature_sampler(&paint.icon_opacity, zoom)),
        }
    }

    fn is_empty(&self) -> bool {
        self.text_size.is_none()
            && self.padding.is_none()
            && self.text_color.is_none()
            && self.text_opacity.is_none()
            && self.halo_color.is_none()
            && self.halo_width.is_none()
            && self.halo_blur.is_none()
            && self.background_color.is_none()
            && self.background_padding.is_none()
            && self.background_radius.is_none()
            && self.shadow_color.is_none()
            && self.shadow_blur.is_none()
            && self.shadow_offset.is_none()
            && self.icon_size.is_none()
            && self.icon_color.is_none()
            && self.icon_opacity.is_none()
    }

    fn values(
        &self,
        palette: &Palette,
        cx: &EvalContext<'_>,
        feature: &dyn FeatureAccess,
        state: Option<&dyn StateAccess>,
    ) -> SymbolFeatureValues {
        let number =
            |s: &Option<Sampler<'_, f64>>| s.as_ref().map(|s| s.sample(palette, feature, state).map(|v| v as f32));
        let color = |s: &Option<Sampler<'_, Color>>| s.as_ref().map(|s| s.sample_palette(palette, feature, state));
        SymbolFeatureValues {
            text_size: number(&self.text_size),
            padding: self.padding.map(|p| p.eval(cx) as f32),
            text_color: color(&self.text_color),
            text_opacity: number(&self.text_opacity),
            halo_color: color(&self.halo_color),
            halo_width: number(&self.halo_width),
            halo_blur: number(&self.halo_blur),
            background_color: color(&self.background_color),
            background_padding: self.background_padding.map(|p| p.eval(cx).map(|v| v as f32)),
            background_radius: number(&self.background_radius),
            shadow_color: color(&self.shadow_color),
            shadow_blur: number(&self.shadow_blur),
            shadow_offset: self
                .shadow_offset
                .as_ref()
                .map(|s| s.sample(palette, feature, state).map(|o| o.map(|v| v as f32))),
            icon_size: number(&self.icon_size),
            icon_color: color(&self.icon_color),
            icon_opacity: number(&self.icon_opacity),
        }
    }
}

impl Builder {
    /// Builds a symbol layer's labels into `out.symbols`. Their glyphs get atlas entries in
    /// [`resolve_glyphs`](Self::resolve_glyphs), once the whole tile is laid out.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_symbols(
        &mut self,
        layer: &LayerBuild,
        build: &SymbolBuild,
        mvt: &level_mvt::Layer<'_>,
        keys: &[(String, Option<u32>)],
        scale: f64,
        zoom: f64,
        tile_zoom: u8,
        spec: &BuildSpec,
        states: Option<&StateTable>,
        out: &mut TileBuckets,
    ) {
        let Some(resources) = spec.symbols.as_deref() else { return };
        let reads_state = build.reads_state();
        let (layout, placement) = (&build.symbol.layout, build.symbol.layout.placement);
        let fonts = &*resources.fonts;
        // Text needs a font; with none (an engine without fonts), only icons show.
        let stack = if layout.text.is_some() { font_stack(fonts, &build.fonts) } else { Vec::new() };
        let text_property = layout.text.as_ref().filter(|_| !stack.is_empty());
        let icon_property = layout.icon.as_ref();
        if text_property.is_none() && icon_property.is_none() {
            return;
        }
        // Tile units per logical px at the evaluation zoom: an over-zoomed tile is shown larger.
        let units_per_px = f64::from(EXTENT) / (TILE_PX * (zoom - f64::from(tile_zoom)).max(0.0).exp2());
        let samplers = ValueSamplers::new(&build.symbol, zoom);
        let palette = &*spec.palette;
        let variant_anchors: Vec<StyleAnchor> = layout.text_variable_anchors.clone().unwrap_or_default();
        // Icons may have changed since the last tile.
        self.symbols.icons.clear();

        for (index, feature) in mvt.features().enumerate() {
            let Ok(feature) = feature else {
                out.skipped_features += 1;
                continue;
            };
            let geom_type = feature.geom_type();
            let wanted = match placement {
                SymbolPlacement::Point => geom_type != GeomType::Unknown,
                SymbolPlacement::Line | SymbolPlacement::LineCenter => {
                    matches!(geom_type, GeomType::LineString | GeomType::Polygon)
                }
            };
            if !wanted {
                continue;
            }
            let access = MvtFeature { feature: &feature, keys };
            let mut cx = EvalContext::new(palette).with_zoom(zoom).with_feature(&access);
            if let Some(language) = spec.language.as_deref() {
                cx = cx.with_language(language);
            }
            if let Some(filter) = &layer.filter
                && filter.eval_bool(&cx) != Some(true)
            {
                continue;
            }
            let text = text_property.map(|p| p.eval(&cx)).filter(|text| !text.trim().is_empty());
            let icon_name = icon_property.map(|p| p.eval(&cx)).filter(|name| !name.is_empty());
            let icon = icon_name.as_deref().and_then(|name| self.symbols.icon(&resources.icons, name));
            if text.is_none() && icon.is_none() {
                continue;
            }
            if feature.geometry(&mut self.geometry).is_err() {
                out.skipped_features += 1;
                continue;
            }
            self.rescale(scale);

            let symbols = &mut out.symbols;
            let scratch = &mut self.symbols;
            let icon = icon.map(|(id, size_dp)| SymbolIcon {
                id,
                size_dp,
                anchor: text_anchor(layout.icon_anchor.eval(&cx)),
                offset_dp: layout.icon_offset.eval(&cx).map(|v| v as f32),
                rotate: layout.icon_rotate.eval(&cx) as f32,
            });
            let transform = text_transform(layout.text_transform.eval(&cx));
            let letter_spacing_em = layout.text_letter_spacing.eval(&cx) as f32;
            let first_symbol = symbols.symbols.len();
            match placement {
                SymbolPlacement::Point => {
                    scratch.anchors.clear();
                    point_anchors(&self.geometry, &self.scaled, &self.rings, &mut scratch.anchors);
                    if scratch.anchors.is_empty() {
                        continue;
                    }
                    let point_text = text.as_deref().and_then(|text| {
                        layout_point_text(scratch, symbols, fonts, text, &stack, layout, &variant_anchors, &cx)
                    });
                    if point_text.is_none() && icon.is_none() {
                        continue;
                    }
                    for anchor in &scratch.anchors {
                        symbols.symbols.push(Symbol {
                            layer: layer.layer,
                            key: 0,
                            anchor: anchor.point.map(|v| v as f32),
                            sort_key: 0.0,
                            feature: index as u32,
                            slant: 0.0,
                            line: None,
                            text: point_text.clone(),
                            icon,
                            values: None,
                            id: None,
                        });
                    }
                }
                SymbolPlacement::Line | SymbolPlacement::LineCenter => {
                    let pending_start = scratch.pending.len();
                    let glyphs_start = symbols.glyphs.len() as u32;
                    // The text, shaped along a straight baseline, and its width.
                    let mut line_text = None;
                    let mut width_em = 0.0;
                    if let Some(text) = &text {
                        let options = ShapeOptions { transform, letter_spacing_em };
                        scratch.shaper.shape_line_label_into(fonts, text, &stack, &options, &mut scratch.line_shape);
                        let shape = &scratch.line_shape;
                        if !shape.glyphs.is_empty() {
                            let half = shape.width_em / 2.0;
                            for glyph in &shape.glyphs {
                                scratch.pending.push(PendingGlyph {
                                    index: symbols.glyphs.len() as u32,
                                    key: GlyphKey::new(glyph.font, glyph.glyph),
                                    origin_em: [
                                        glyph.x_em + glyph.x_offset_em - half,
                                        shape.baseline_offset_em + glyph.y_offset_em,
                                    ],
                                });
                                symbols.glyphs.push(SymbolGlyph::default());
                            }
                            width_em = f64::from(shape.width_em);
                            line_text = Some(SymbolText::Line {
                                glyphs: glyphs_start..symbols.glyphs.len() as u32,
                                width_em: shape.width_em,
                            });
                        }
                    }
                    if line_text.is_none() && icon.is_none() {
                        continue;
                    }
                    // The label's length on the line and its em, in tile units, at a zoom with `upp` tile units per px.
                    let measure = |cx: &EvalContext<'_>, upp: f64| {
                        let em = layout.text_size.eval(cx) * upp;
                        let icon_length = icon
                            .as_ref()
                            .map_or(0.0, |icon| f64::from(icon.size_dp[0]) * layout.icon_size.eval(cx) * upp);
                        ((width_em * em).max(icon_length), em)
                    };
                    let (label_length, em) = measure(&cx, units_per_px);
                    let max_angle = layout.max_angle.eval(&cx).to_radians();
                    // The anchors' lattice at each zoom level from the tile's own up to this one (see `Lattice`), with
                    // the label's length, em and bend there: the last is this level's.
                    let tile_upp = f64::from(EXTENT) / TILE_PX;
                    let tile_cx = cx.with_zoom(f64::from(tile_zoom));
                    let (tile_length, tile_em) = measure(&tile_cx, tile_upp);
                    let base = layout.spacing.eval(&tile_cx) * tile_upp;
                    let start = tile_length / 2.0 + LINE_START_EM * tile_em;
                    let top = (zoom.floor().clamp(0.0, 255.0) as u8).max(tile_zoom);
                    scratch.levels.clear();
                    for level in tile_zoom..=top {
                        let (level_cx, upp) = if level == top {
                            (cx, units_per_px)
                        } else {
                            (cx.with_zoom(f64::from(level)), tile_upp / f64::from(level - tile_zoom).exp2())
                        };
                        let (length, em) = if level == top { (label_length, em) } else { measure(&level_cx, upp) };
                        let spacing = widened(layout.spacing.eval(&level_cx) * upp, length);
                        let Some(lattice) = Lattice::new(base, base * upp / tile_upp, spacing, start) else { break };
                        let max_angle = layout.max_angle.eval(&level_cx).to_radians();
                        scratch.levels.push(LevelFit { level, lattice, length, em, max_angle });
                    }
                    let closed = geom_type == GeomType::Polygon;
                    let mut any = false;
                    for ring in &self.rings {
                        scratch.line.clear();
                        scratch
                            .line
                            .extend(self.scaled[ring.clone()].iter().map(|&[x, y]| [f64::from(x), f64::from(y)]));
                        if closed && let Some(&first) = scratch.line.first() {
                            scratch.line.push(first);
                        }
                        if scratch.line.len() < 2 {
                            continue;
                        }
                        scratch.anchors.clear();
                        scratch.anchor_levels.clear();
                        match placement {
                            SymbolPlacement::LineCenter => {
                                center_anchor(&scratch.line, label_length, em, max_angle, &mut scratch.anchors);
                                scratch.anchor_levels.resize(scratch.anchors.len(), tile_zoom);
                            }
                            _ => {
                                let levels = &scratch.levels;
                                let (Some(first), Some(here)) = (levels.first(), levels.last()) else { continue };
                                let line = &scratch.line;
                                // The lattice's anchors here, each with its level: the lowest whose lattice has it
                                // (and every one's above).
                                here.anchors(line, &mut scratch.anchors);
                                scratch.anchor_levels.resize(scratch.anchors.len(), here.level);
                                for fit in levels.iter().rev().skip(1) {
                                    scratch.level_anchors.clear();
                                    fit.anchors(line, &mut scratch.level_anchors);
                                    let mut lower = false;
                                    for (anchor, level) in scratch.anchors.iter().zip(&mut scratch.anchor_levels) {
                                        let there = scratch
                                            .level_anchors
                                            .iter()
                                            .any(|a| distance(a.point, anchor.point) < 0.01);
                                        if *level == fit.level + 1 && there {
                                            *level = fit.level;
                                            lower = true;
                                        }
                                    }
                                    if !lower {
                                        break;
                                    }
                                }
                                // A line with no room on the lattice at the tile's own zoom gets one label in its
                                // middle, from the lowest level it fits at up, so it keeps its place while the lattice
                                // fills in around it. Where it and a lattice anchor would crowd each other (within
                                // half a step at the level where both are first), the one there first stays and the
                                // other never comes; so every layout agrees on each.
                                let crowded = if levels.len() == 1 {
                                    scratch.anchors.is_empty()
                                } else {
                                    scratch.level_anchors.clear();
                                    first.anchors(line, &mut scratch.level_anchors);
                                    scratch.level_anchors.is_empty()
                                };
                                let middle = (crowded && !continues(line))
                                    .then(|| {
                                        levels.iter().find_map(|fit| {
                                            scratch.level_anchors.clear();
                                            center_anchor(
                                                line,
                                                fit.length,
                                                fit.em,
                                                fit.max_angle,
                                                &mut scratch.level_anchors,
                                            );
                                            scratch.level_anchors.first().map(|&anchor| (anchor, fit.level))
                                        })
                                    })
                                    .flatten();
                                if let Some((middle, from)) = middle {
                                    let near = |anchor: &LineAnchor, level: u8| {
                                        let step = levels[usize::from(level - first.level)].lattice.step;
                                        distance(anchor.point, middle.point) < step / 2.0
                                    };
                                    let mut pairs = scratch.anchors.iter().zip(&scratch.anchor_levels);
                                    if !pairs.any(|(anchor, &level)| level < from && near(anchor, from)) {
                                        let mut kept = 0;
                                        for i in 0..scratch.anchors.len() {
                                            let (anchor, level) = (scratch.anchors[i], scratch.anchor_levels[i]);
                                            if level < from || !near(&anchor, level) {
                                                scratch.anchors[kept] = anchor;
                                                scratch.anchor_levels[kept] = level;
                                                kept += 1;
                                            }
                                        }
                                        scratch.anchors.truncate(kept);
                                        scratch.anchor_levels.truncate(kept);
                                        scratch.anchors.insert(0, middle);
                                        scratch.anchor_levels.insert(0, from);
                                    }
                                }
                            }
                        }
                        if scratch.anchors.is_empty() {
                            continue;
                        }
                        any = true;
                        let path_start = symbols.paths.len() as u32;
                        symbols.paths.extend(scratch.line.iter().map(|&[x, y]| [x as f32, y as f32]));
                        let path = path_start..symbols.paths.len() as u32;
                        for (anchor, &level) in scratch.anchors.iter().zip(&scratch.anchor_levels) {
                            symbols.symbols.push(Symbol {
                                layer: layer.layer,
                                key: 0,
                                anchor: anchor.point.map(|v| v as f32),
                                sort_key: 0.0,
                                feature: index as u32,
                                slant: 0.0,
                                line: Some(SymbolLine { path: path.clone(), segment: anchor.segment, level }),
                                text: line_text.clone(),
                                icon,
                                values: None,
                                id: None,
                            });
                        }
                    }
                    if !any {
                        // No room on any of its lines: its glyphs aren't needed.
                        symbols.glyphs.truncate(glyphs_start as usize);
                        scratch.pending.truncate(pending_start);
                        continue;
                    }
                }
            }
            // What every anchor of the feature shares.
            let mut hasher = FxHasher::default();
            hasher.write(text.as_deref().unwrap_or_default().as_bytes());
            hasher.write_u8(0xff);
            hasher.write(icon_name.as_deref().unwrap_or_default().as_bytes());
            let key = hasher.finish();
            let sort_key = layout.sort_key.as_ref().map_or(0.0, |p| p.eval(&cx) as f32);
            let slant = layout.text_slant.eval(&cx) as f32;
            let id = feature.id().filter(|_| reads_state);
            let state = id.and_then(|id| states?.get(&id)).map(|s| s as &dyn StateAccess);
            let values = (!samplers.is_empty()).then(|| {
                symbols.values.push(samplers.values(palette, &cx, &access, state));
                symbols.values.len() as u32 - 1
            });
            for symbol in &mut symbols.symbols[first_symbol..] {
                symbol.key = key;
                symbol.sort_key = sort_key;
                symbol.slant = slant;
                symbol.values = values;
                symbol.id = id;
            }
        }
    }
    /// Gives the tile's glyphs their atlas entries and pins them: glyphs already in the atlas under one lock, the
    /// others rasterised outside it and inserted under a second one.
    pub(crate) fn resolve_glyphs(&mut self, spec: &BuildSpec, out: &mut TileSymbols) {
        let scratch = &mut self.symbols;
        let Some(resources) = spec.symbols.as_deref() else {
            scratch.pending.clear();
            return;
        };
        if scratch.pending.is_empty() {
            return;
        }
        let mut keys: Vec<GlyphKey> = scratch.pending.iter().map(|p| p.key).collect();
        keys.sort_unstable();
        keys.dedup();
        let mut entries: FxHashMap<GlyphKey, AtlasEntry> = FxHashMap::default();
        let mut pinned = Vec::with_capacity(keys.len());
        let mut missing = Vec::new();
        {
            let mut atlas = lock_atlas(&resources.glyphs);
            for &key in &keys {
                match atlas.get(key) {
                    Some(entry) => {
                        atlas.pin(key);
                        pinned.push(key);
                        entries.insert(key, entry);
                    }
                    None => missing.push(key),
                }
            }
        }
        if !missing.is_empty() {
            let bitmaps: Vec<(GlyphKey, GlyphBitmap)> = missing
                .into_iter()
                .map(|key| {
                    let bitmap =
                        scratch.rasterizer.rasterize(&resources.fonts, key.font, key.glyph).unwrap_or_else(|e| {
                            log::warn!("glyph {} of {} not rendered: {e}", key.glyph, key.font);
                            GlyphBitmap::empty()
                        });
                    (key, bitmap)
                })
                .collect();
            let mut atlas = lock_atlas(&resources.glyphs);
            for (key, bitmap) in &bitmaps {
                // Another worker may have inserted it meanwhile; `insert` then returns its entry.
                let entry = match atlas.insert(*key, bitmap) {
                    Ok(entry) => {
                        atlas.pin(*key);
                        pinned.push(*key);
                        entry
                    }
                    Err(e) => {
                        log::warn!("glyph {} of {} left out of the atlas: {e}", key.glyph, key.font);
                        AtlasEntry::EMPTY
                    }
                };
                entries.insert(*key, entry);
            }
        }
        let texel = 1.0 / SDF_PX_PER_EM;
        for pending in scratch.pending.drain(..) {
            let atlas = entries.get(&pending.key).copied().unwrap_or(AtlasEntry::EMPTY);
            let [x, y] = pending.origin_em;
            let left = x + f32::from(atlas.bearing_x) * texel;
            let top = y - f32::from(atlas.bearing_y) * texel;
            out.glyphs[pending.index as usize] = SymbolGlyph {
                rect_em: [left, top, left + f32::from(atlas.width) * texel, top + f32::from(atlas.height) * texel],
                atlas,
            };
        }
        out.pins = GlyphPins { atlas: Some(resources.glyphs.clone()), keys: pinned };
    }
}

/// Lays out a point label's text once for each anchor it may take, queueing its glyphs; `None` if it has none to draw.
#[allow(clippy::too_many_arguments)]
fn layout_point_text(
    scratch: &mut SymbolScratch,
    symbols: &mut TileSymbols,
    fonts: &FontLibrary,
    text: &str,
    stack: &[FontId],
    layout: &level_style::SymbolLayout,
    variant_anchors: &[StyleAnchor],
    cx: &EvalContext<'_>,
) -> Option<SymbolText> {
    let max_width = layout.text_max_width.eval(cx) as f32;
    let mut options = PointLayoutOptions {
        max_width_em: (max_width > 0.0).then_some(max_width),
        line_height_em: layout.text_line_height.eval(cx) as f32,
        letter_spacing_em: layout.text_letter_spacing.eval(cx) as f32,
        justify: justify(layout.text_justify.eval(cx)),
        anchor: text_anchor(layout.text_anchor.eval(cx)),
        offset_em: layout.text_offset.eval(cx).map(|v| v as f32),
        transform: text_transform(layout.text_transform.eval(cx)),
    };
    let tried: Vec<Anchor> = if variant_anchors.is_empty() {
        vec![options.anchor]
    } else {
        variant_anchors.iter().map(|&a| text_anchor(a)).collect()
    };
    let first_variant = symbols.variants.len() as u32;
    for anchor in tried {
        options.anchor = anchor;
        scratch.shaper.layout_point_into(fonts, text, stack, &options, &mut scratch.layout);
        if scratch.layout.glyphs.is_empty() {
            break;
        }
        let start = symbols.glyphs.len() as u32;
        for glyph in &scratch.layout.glyphs {
            scratch.pending.push(PendingGlyph {
                index: symbols.glyphs.len() as u32,
                key: GlyphKey::new(glyph.font, glyph.glyph),
                origin_em: [glyph.x_em, glyph.y_em],
            });
            symbols.glyphs.push(SymbolGlyph::default());
        }
        symbols.variants.push(TextVariant {
            anchor,
            glyphs: start..symbols.glyphs.len() as u32,
            bounds_em: scratch.layout.bounds_em,
        });
    }
    let variants = first_variant..symbols.variants.len() as u32;
    (!variants.is_empty()).then_some(SymbolText::Point { variants })
}

/// Whether a point is inside the tile.
fn in_tile([x, y]: [f64; 2]) -> bool {
    let extent = f64::from(EXTENT);
    (0.0..extent).contains(&x) && (0.0..extent).contains(&y)
}

/// Anchors for point placement: every point, the first vertex of each line, each polygon's pole of inaccessibility.
fn point_anchors(geometry: &Geometry, scaled: &[[i32; 2]], rings: &[Range<usize>], out: &mut Vec<LineAnchor>) {
    let point = |[x, y]: [i32; 2]| [f64::from(x), f64::from(y)];
    match geometry.kind() {
        GeomType::Point => out.extend(scaled.iter().map(|&p| LineAnchor { point: point(p), segment: 0 })),
        GeomType::LineString => out.extend(
            rings.iter().filter_map(|r| scaled.get(r.start)).map(|&p| LineAnchor { point: point(p), segment: 0 }),
        ),
        GeomType::Polygon => {
            let mut first = 0;
            for &end in geometry.polygon_ends() {
                let end = (end as usize).min(rings.len());
                let polygon: Vec<&[[i32; 2]]> = rings[first.min(end)..end].iter().map(|r| &scaled[r.clone()]).collect();
                first = end;
                if let Some(pole) = pole_of_inaccessibility(&polygon, POLE_PRECISION) {
                    out.push(LineAnchor { point: pole, segment: 0 });
                }
            }
        }
        GeomType::Unknown => {}
    }
    out.retain(|anchor| in_tile(anchor.point));
}

fn distance(a: [f64; 2], b: [f64; 2]) -> f64 {
    (b[0] - a[0]).hypot(b[1] - a[1])
}

/// Where a feature's line labels may go along its lines: every `step` tile units, counting from `start` into a line
/// that starts in the tile and from `continued` into one that comes from outside it (each taken modulo the step, so
/// the lattice runs back towards the line's start too).
///
/// At the tile's own zoom this is MapLibre's placement (`getAnchors`): labels `spacing` apart, the first half a label
/// plus 2 em from the start of a line that starts in the tile, or half the spacing into a line that continues a
/// neighbour's (as the neighbour's anchors would go on). An over-zoomed tile is laid out again for each zoom level it
/// is shown at, and there the step is the spacing at the tile's zoom, halved for each level above it, times the power
/// of two that brings it to the spacing wanted at that level, with the same starts. Every anchor of one level is then
/// an anchor of the next: street names stay where they are (keeping their cross-tile ids, so they don't fade out and
/// in) while the map zooms in, and new ones join them in between as room grows.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Lattice {
    step: f64,
    start: f64,
    continued: f64,
}

impl Lattice {
    /// `base`: the spacing at the tile's zoom; `unit`: those px at the zoom laid out for; `spacing`: the spacing wanted
    /// there (see [`widened`]); `start`: the first label's distance into a line at the tile's zoom. All in tile units.
    /// `None` if the spacing isn't a positive number.
    fn new(base: f64, unit: f64, spacing: f64, start: f64) -> Option<Self> {
        // The power of two that makes the step at least the spacing (with some slack for rounding).
        let doublings = ((spacing / unit).log2() - 1e-6).ceil();
        let step = unit * doublings.exp2();
        (step > 0.0 && step.is_finite() && base.is_finite()).then_some(Self { step, start, continued: base / 2.0 })
    }
}

/// The spacing between labels `label_length` long: those longer than three quarters of `spacing` still get a quarter
/// of it between them.
fn widened(spacing: f64, label_length: f64) -> f64 {
    if spacing - label_length < spacing / 4.0 { label_length + spacing / 4.0 } else { spacing }
}

/// Whether a line comes from outside the tile (it continues a neighbour's).
fn continues(line: &[[f64; 2]]) -> bool {
    !in_tile(line[0]) || line[0][0] == 0.0 || line[0][1] == 0.0
}

/// Anchors on `lattice` along `line`, for a label `label_length` long with `em` tile units per em that may bend at
/// most `max_angle` radians within any 1 em. Returns whether the line comes from outside the tile.
fn line_anchors(
    line: &[[f64; 2]],
    lattice: &Lattice,
    label_length: f64,
    em: f64,
    max_angle: f64,
    out: &mut Vec<LineAnchor>,
) -> bool {
    let continued = continues(line);
    let offset = if continued { lattice.continued } else { lattice.start }.rem_euclid(lattice.step);
    resample(line, offset, lattice.step, label_length, em, max_angle, false, out);
    continued
}

/// A line label at one zoom level the tile may be laid out for: that level's lattice, and the label's length, em and
/// bend limit there (tile units, radians).
#[derive(Clone, Copy, Debug)]
struct LevelFit {
    level: u8,
    lattice: Lattice,
    length: f64,
    em: f64,
    max_angle: f64,
}

impl LevelFit {
    /// The line's anchors on this level's lattice.
    fn anchors(&self, line: &[[f64; 2]], out: &mut Vec<LineAnchor>) {
        line_anchors(line, &self.lattice, self.length, self.em, self.max_angle, out);
    }
}

/// Places anchors `spacing` apart starting at distance `offset` along the line, keeping those inside the tile where
/// the whole label fits on the line without bending too much.
#[allow(clippy::too_many_arguments)]
fn resample(
    line: &[[f64; 2]],
    offset: f64,
    spacing: f64,
    label_length: f64,
    em: f64,
    max_angle: f64,
    middle: bool,
    out: &mut Vec<LineAnchor>,
) {
    let half = label_length / 2.0;
    let length: f64 = line.windows(2).map(|s| distance(s[0], s[1])).sum();
    let mut travelled = 0.0;
    let mut marked = offset - spacing;
    for (i, segment) in line.windows(2).enumerate() {
        let (a, b) = (segment[0], segment[1]);
        let segment_length = distance(a, b);
        while marked + spacing < travelled + segment_length {
            marked += spacing;
            let t = (marked - travelled) / segment_length;
            let point = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
            if in_tile(point) && marked - half >= 0.0 && marked + half <= length {
                let anchor = LineAnchor { point, segment: i as u32 };
                if check_max_angle(line, &anchor, label_length, em, max_angle) {
                    out.push(anchor);
                }
            }
            if middle {
                return;
            }
        }
        travelled += segment_length;
    }
}

/// The middle of `line`, if the label fits there (`line_center` placement).
fn center_anchor(line: &[[f64; 2]], label_length: f64, em: f64, max_angle: f64, out: &mut Vec<LineAnchor>) {
    let length: f64 = line.windows(2).map(|s| distance(s[0], s[1])).sum();
    if label_length > length {
        return;
    }
    // Any spacing longer than the line gives the one mark in the middle.
    resample(line, length / 2.0, 2.0 * length + 1.0, label_length, em, max_angle, true, out);
}

/// Whether a label `label_length` long centred on `anchor` stays on the line and turns by at most `max_angle` within
/// any `window` of it (MapLibre's `checkMaxAngle`).
fn check_max_angle(line: &[[f64; 2]], anchor: &LineAnchor, label_length: f64, window: f64, max_angle: f64) -> bool {
    let half = label_length / 2.0;
    // Back to the vertex before the label's start.
    let mut index = anchor.segment as usize + 1;
    let mut along = 0.0;
    let mut point = anchor.point;
    while along > -half {
        if index == 0 {
            return false;
        }
        index -= 1;
        along -= distance(line[index], point);
        point = line[index];
    }
    along += distance(line[index], line[index + 1]);
    index += 1;
    // Forward over the label's corners, summing their turns within the window.
    let mut corners: std::collections::VecDeque<(f64, f64)> = std::collections::VecDeque::new();
    let mut turned = 0.0;
    while along < half {
        let (Some(&previous), Some(&current), Some(&next)) =
            (line.get(index - 1), line.get(index), line.get(index + 1))
        else {
            return false;
        };
        let heading = |a: [f64; 2], b: [f64; 2]| (b[1] - a[1]).atan2(b[0] - a[0]);
        let delta = heading(previous, current) - heading(current, next);
        let delta =
            ((delta + 3.0 * std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI).abs();
        corners.push_back((along, delta));
        turned += delta;
        while corners.front().is_some_and(|&(at, _)| along - at > window) {
            turned -= corners.pop_front().map_or(0.0, |(_, d)| d);
        }
        if turned > max_angle {
            return false;
        }
        index += 1;
        along += distance(current, next);
    }
    true
}

/// A square cell of the pole search: its centre, half its side, and the signed distance from its centre to the polygon
/// (positive inside).
#[derive(Clone, Copy, Debug)]
struct Cell {
    center: [f64; 2],
    half: f64,
    distance: f64,
}

impl Cell {
    fn new(center: [f64; 2], half: f64, polygon: &[&[[i32; 2]]]) -> Self {
        Self { center, half, distance: signed_distance(center, polygon) }
    }

    /// The farthest any point in the cell can be from the polygon's edges.
    fn potential(&self) -> f64 {
        self.distance + self.half * std::f64::consts::SQRT_2
    }
}

impl PartialEq for Cell {
    fn eq(&self, other: &Self) -> bool {
        self.potential() == other.potential()
    }
}

impl Eq for Cell {}

impl PartialOrd for Cell {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Cell {
    fn cmp(&self, other: &Self) -> Ordering {
        self.potential().total_cmp(&other.potential())
    }
}

/// The interior point of a polygon (outer ring first, then holes) farthest from its edges, to within `precision`
/// (Mapbox's polylabel): cells that could hold a farther point are split until none can beat the best by more than
/// the precision.
fn pole_of_inaccessibility(polygon: &[&[[i32; 2]]], precision: f64) -> Option<[f64; 2]> {
    let outer = polygon.first().filter(|ring| ring.len() >= 3)?;
    let (mut min, mut max) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
    for &[x, y] in outer.iter() {
        let p = [f64::from(x), f64::from(y)];
        min = [min[0].min(p[0]), min[1].min(p[1])];
        max = [max[0].max(p[0]), max[1].max(p[1])];
    }
    let size = [max[0] - min[0], max[1] - min[1]];
    let cell = size[0].min(size[1]);
    if cell <= 0.0 {
        return Some(min);
    }
    let mut queue = BinaryHeap::new();
    let half = cell / 2.0;
    let mut x = min[0];
    while x < max[0] {
        let mut y = min[1];
        while y < max[1] {
            queue.push(Cell::new([x + half, y + half], half, polygon));
            y += cell;
        }
        x += cell;
    }
    // Start from the centroid, or the box's centre when that's better.
    let mut best = Cell::new(centroid(outer).unwrap_or([min[0] + size[0] / 2.0, min[1] + size[1] / 2.0]), 0.0, polygon);
    let center = Cell::new([min[0] + size[0] / 2.0, min[1] + size[1] / 2.0], 0.0, polygon);
    if center.distance > best.distance {
        best = center;
    }
    while let Some(cell) = queue.pop() {
        if cell.distance > best.distance {
            best = cell;
        }
        if cell.potential() - best.distance <= precision {
            continue;
        }
        let half = cell.half / 2.0;
        let [cx, cy] = cell.center;
        for [dx, dy] in [[-half, -half], [half, -half], [-half, half], [half, half]] {
            queue.push(Cell::new([cx + dx, cy + dy], half, polygon));
        }
    }
    Some(best.center)
}

/// A ring's area-weighted centroid.
fn centroid(ring: &[[i32; 2]]) -> Option<[f64; 2]> {
    let (mut area, mut x, mut y) = (0.0, 0.0, 0.0);
    for (i, &a) in ring.iter().enumerate() {
        let b = ring[(i + 1) % ring.len()];
        let (a, b) = ([f64::from(a[0]), f64::from(a[1])], [f64::from(b[0]), f64::from(b[1])]);
        let f = a[0] * b[1] - b[0] * a[1];
        x += (a[0] + b[0]) * f;
        y += (a[1] + b[1]) * f;
        area += f * 3.0;
    }
    (area != 0.0).then(|| [x / area, y / area])
}

/// The distance from `p` to the polygon's edges: positive inside (by the even-odd rule over all rings), negative
/// outside.
fn signed_distance(p: [f64; 2], polygon: &[&[[i32; 2]]]) -> f64 {
    let mut inside = false;
    let mut nearest = f64::INFINITY;
    for ring in polygon {
        for (i, &a) in ring.iter().enumerate() {
            let b = ring[(i + 1) % ring.len()];
            let (a, b) = ([f64::from(a[0]), f64::from(a[1])], [f64::from(b[0]), f64::from(b[1])]);
            if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
                inside = !inside;
            }
            nearest = nearest.min(segment_distance(p, a, b));
        }
    }
    if inside { nearest } else { -nearest }
}

fn segment_distance(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let d = [b[0] - a[0], b[1] - a[1]];
    let length2 = d[0] * d[0] + d[1] * d[1];
    let t = if length2 > 0.0 { (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / length2).clamp(0.0, 1.0) } else { 0.0 };
    distance(p, [a[0] + t * d[0], a[1] + t * d[1]])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x: i32, y: i32, side: i32) -> Vec<[i32; 2]> {
        vec![[x, y], [x + side, y], [x + side, y + side], [x, y + side]]
    }

    #[test]
    fn poles_are_the_points_farthest_inside() {
        // A square's pole is its centre.
        let outer = square(0, 0, 1000);
        let pole = pole_of_inaccessibility(&[&outer], 1.0).unwrap();
        assert!(distance(pole, [500.0, 500.0]) < 2.0, "{pole:?}");
        // An L shape: in the thick part's middle, not at its centroid (which is outside the thick part's widest spot).
        let l = vec![[0, 0], [1000, 0], [1000, 300], [300, 300], [300, 1000], [0, 1000]];
        let pole = pole_of_inaccessibility(&[&l], 1.0).unwrap();
        assert!(signed_distance(pole, &[&l]) > 140.0, "{pole:?} is only {} inside", signed_distance(pole, &[&l]));
        // A hole in the middle pushes it aside, and it's never in the hole.
        let hole = square(300, 300, 400);
        let pole = pole_of_inaccessibility(&[&outer, &hole], 1.0).unwrap();
        assert!(signed_distance(pole, &[&outer, &hole]) > 100.0, "{pole:?}");
        // Degenerate rings don't panic.
        assert!(pole_of_inaccessibility(&[&[[0, 0], [10, 0]]], 1.0).is_none());
        assert_eq!(pole_of_inaccessibility(&[&[[5, 5], [5, 5], [5, 5]]], 1.0), Some([5.0, 5.0]));
    }

    /// The lattice at the tile's own zoom for a label `length` long with `em` tile units per em.
    fn tile_lattice(spacing: f64, length: f64, em: f64) -> Lattice {
        Lattice::new(spacing, spacing, widened(spacing, length), length / 2.0 + LINE_START_EM * em).unwrap()
    }

    #[test]
    fn line_anchors_are_spaced_and_fit() {
        // A straight line across the tile, 4000 units, starting inside it.
        let line = [[48.0, 2000.0], [4048.0, 2000.0]];
        let lattice = tile_lattice(1000.0, 200.0, 20.0);
        let mut anchors = Vec::new();
        assert!(!line_anchors(&line, &lattice, 200.0, 20.0, 0.8, &mut anchors));
        let xs: Vec<f64> = anchors.iter().map(|a| a.point[0]).collect();
        // The first is half a label plus 2 em from the start; then every 1000 units while inside the tile.
        assert!((xs[0] - (48.0 + 100.0 + 40.0)).abs() < 1e-9, "{xs:?}");
        assert!(xs.windows(2).all(|w| (w[1] - w[0] - 1000.0).abs() < 1e-9), "{xs:?}");
        assert!(xs.iter().all(|&x| x < f64::from(EXTENT)));
        assert_eq!(xs.len(), 4);

        // A line coming from outside starts half a spacing in.
        anchors.clear();
        assert!(line_anchors(&[[-500.0, 100.0], [3000.0, 100.0]], &lattice, 200.0, 20.0, 0.8, &mut anchors));
        assert!((anchors[0].point[0] - 0.0).abs() < 1e-9, "{:?}", anchors[0]);

        // Shorter than the spacing: still the first label, 2 em plus half its length from the start.
        anchors.clear();
        line_anchors(&[[100.0, 100.0], [500.0, 100.0]], &lattice, 200.0, 20.0, 0.8, &mut anchors);
        assert_eq!(anchors.len(), 1);
        assert!((anchors[0].point[0] - 240.0).abs() < 1e-9, "{anchors:?}");
        // Too short for that: none (the builder then tries the middle).
        anchors.clear();
        line_anchors(&[[100.0, 100.0], [330.0, 100.0]], &lattice, 200.0, 20.0, 0.8, &mut anchors);
        assert!(anchors.is_empty());

        // Labels longer than three quarters of the spacing get a quarter of it between them, at least.
        assert!(tile_lattice(1000.0, 900.0, 20.0).step >= 1150.0);
    }

    #[test]
    fn line_anchors_stay_as_the_tile_is_laid_out_for_higher_zooms() {
        // A winding street, in and out of the tile, and a label 100 px long with 12 px text, 200 px apart: at the
        // tile's zoom (8 tile units per px), then one and two levels up.
        let street: Vec<[f64; 2]> = (0..60)
            .map(|i| {
                let t = f64::from(i) / 59.0;
                [-200.0 + 4400.0 * t, 2000.0 + 500.0 * (t * 5.0).sin()]
            })
            .collect();
        let starting: Vec<[f64; 2]> = street.iter().map(|&[x, y]| [x.max(30.0), y]).collect();
        for line in [&street, &starting] {
            let at = |level: i32| {
                let upp = 8.0 / f64::from(level).exp2();
                let lattice = Lattice::new(1600.0, 200.0 * upp, 200.0 * upp, 400.0 + 2.0 * 96.0).unwrap();
                let mut anchors = Vec::new();
                line_anchors(line, &lattice, 100.0 * upp, 12.0 * upp, 45f64.to_radians(), &mut anchors);
                anchors.into_iter().map(|a| a.point).collect::<Vec<_>>()
            };
            let (z0, z1, z2) = (at(0), at(1), at(2));
            assert!(z0.len() >= 3, "{z0:?}");
            for (lower, upper) in [(&z0, &z1), (&z1, &z2)] {
                // Every anchor is still there one level up, and more have joined them.
                for p in lower {
                    assert!(upper.iter().any(|q| distance(*p, *q) < 1e-6), "{p:?} is gone from {upper:?}");
                }
                assert!(upper.len() > lower.len() + 1, "{} then {}", lower.len(), upper.len());
            }
        }
    }

    #[test]
    fn labels_dont_bend_around_sharp_corners() {
        // A right angle in the middle of a line: a label across the corner turns 90° within 1 em.
        let line = [[100.0, 100.0], [1100.0, 100.0], [1100.0, 1100.0]];
        let across = LineAnchor { point: [1090.0, 100.0], segment: 0 };
        assert!(!check_max_angle(&line, &across, 200.0, 20.0, 45f64.to_radians()));
        assert!(check_max_angle(&line, &across, 200.0, 20.0, 100f64.to_radians()));
        // Clear of the corner it's fine; a label running off the line's end isn't.
        let clear = LineAnchor { point: [500.0, 100.0], segment: 0 };
        assert!(check_max_angle(&line, &clear, 200.0, 20.0, 45f64.to_radians()));
        let off = LineAnchor { point: [150.0, 100.0], segment: 0 };
        assert!(!check_max_angle(&line, &off, 200.0, 20.0, 45f64.to_radians()));
        // Gentle bends spread over more than the window add up only within it.
        let wiggle: Vec<[f64; 2]> =
            (0..40).map(|i| [100.0 + 50.0 * f64::from(i), 1000.0 + if i % 2 == 0 { 0.0 } else { 4.0 }]).collect();
        let mid = LineAnchor { point: [1050.0, 1002.0], segment: 19 };
        assert!(check_max_angle(&wiggle, &mid, 400.0, 20.0, 45f64.to_radians()));
    }

    #[test]
    fn line_center_labels_sit_in_the_middle_when_they_fit() {
        let mut anchors = Vec::new();
        center_anchor(&[[0.0, 10.0], [300.0, 10.0], [300.0, 110.0]], 100.0, 10.0, 1.0, &mut anchors);
        assert_eq!(anchors, [LineAnchor { point: [200.0, 10.0], segment: 0 }]);
        anchors.clear();
        center_anchor(&[[0.0, 10.0], [50.0, 10.0]], 100.0, 10.0, 1.0, &mut anchors);
        assert!(anchors.is_empty());
    }
}
