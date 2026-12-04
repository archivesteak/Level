//! Building a tile's GPU-ready geometry ("buckets") from its MVT bytes, for the style layers that draw it.
//!
//! Runs on a worker. Each source layer the style uses is decoded once, however many style layers read it; source
//! layers the style doesn't use are never decoded. All geometry is normalised to [`EXTENT`] tile units.
//!
//! A tile is built for one **evaluation zoom** `e` (a whole number): filters see `zoom = e`, and paint that depends on
//! both zoom and feature data is sampled at the zoom stops of the range `[e, e + 1]` (`docs/STYLE.md` §10). Paint
//! that depends only on zoom is a per-frame uniform and isn't built at all.
//!
//! Output is one buffer pair per vertex format ([`MeshKind`]); each style layer gets index ranges into the formats it
//! uses ([`LayerRange`]). Layers of a source layer whose parts with per-frame paint would come out the same (same
//! filter, same geometry, same joins and caps; road casings and fills, typically) share one range. Symbol layers
//! build labels instead ([`symbol`](crate::symbol)), from the same decoded features.
//!
//! **Circles** are one quad per point of a point feature: four [`CircleVertex`] corners around the point, which the
//! shader moves out on screen. Only points inside the tile's own extent are built: a point in the tile's buffer is also
//! in the neighbouring tile, which builds it, and circles aren't clipped to their tile (a circle near the edge reaches
//! into the next tile), so building it twice would draw it twice. Within a layer, circles are ordered by their
//! `sort_key` (lower first, so below), then by feature order.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;

use level_geometry::vertex::{
    CirclePaintVertex, CircleVertex, FillPaintVertex, LinePaintVertex, MAX_PALETTE_TOKENS, dp_i16, dp_u16,
    fraction_u16, palette_slot,
};
use level_geometry::{
    FillBuffers, FillTessellator, LineBuffers, LineCap as GeoCap, LineJoin as GeoJoin, LineStyle, LineTessellator,
    LineVertex,
};
use level_mvt::{Feature, GeomType, Geometry, Tile};
use level_style::{
    Color, EvalClass, EvalContext, Expression, FeatureAccess, GeometryType, Layer, LayerKind, LineCap, LineJoin,
    Palette, PaletteColor, PaletteUse, Property, PropertyType, StateAccess, Style, Value,
};

use crate::state::{StateFeature, StateTable};
use crate::symbol::{SymbolBuild, SymbolResources, SymbolScratch, TileSymbols};

/// The tile extent all bucket geometry uses (MVT's default). Layers with another extent are rescaled.
pub const EXTENT: u32 = 4096;

/// Fill paint computed per feature. Each property is `Some` only when it depends on feature data; the others are
/// per-frame uniforms.
#[derive(Clone, Debug, Default)]
pub struct FillFeaturePaint {
    /// The fill colour.
    pub color: Option<Property<Color>>,
    /// The opacity (folded into the vertex colour's alpha).
    pub opacity: Option<Property<f64>>,
}

impl FillFeaturePaint {
    /// Whether nothing is computed per feature (the layer uses the plain fill format).
    pub fn is_empty(&self) -> bool {
        self.color.is_none() && self.opacity.is_none()
    }
}

/// Line paint computed per feature. Each property is `Some` only when it depends on feature data.
#[derive(Clone, Debug, Default)]
pub struct LineFeaturePaint {
    /// The line colour.
    pub color: Option<Property<Color>>,
    /// The opacity (folded into the vertex colour's alpha).
    pub opacity: Option<Property<f64>>,
    /// The width in dp.
    pub width: Option<Property<f64>>,
    /// The sideways offset in dp.
    pub offset: Option<Property<f64>>,
    /// The edge blur in dp.
    pub blur: Option<Property<f64>>,
}

impl LineFeaturePaint {
    /// Whether nothing is computed per feature (the layer uses the plain line format).
    pub fn is_empty(&self) -> bool {
        self.color.is_none()
            && self.opacity.is_none()
            && self.width.is_none()
            && self.offset.is_none()
            && self.blur.is_none()
    }
}

/// Circle paint computed per feature. Each property is `Some` only when it depends on feature data; the shadow's only
/// when the layer has a shadow.
#[derive(Clone, Debug, Default)]
pub struct CircleFeaturePaint {
    /// The radius in dp.
    pub radius: Option<Property<f64>>,
    /// The fill colour.
    pub color: Option<Property<Color>>,
    /// The fill opacity (folded into the fill colour's alpha).
    pub opacity: Option<Property<f64>>,
    /// The stroke width in dp.
    pub stroke_width: Option<Property<f64>>,
    /// The stroke colour.
    pub stroke_color: Option<Property<Color>>,
    /// The stroke opacity (folded into the stroke colour's alpha).
    pub stroke_opacity: Option<Property<f64>>,
    /// The blur, as a fraction of the radius.
    pub blur: Option<Property<f64>>,
    /// The shadow's colour.
    pub shadow_color: Option<Property<Color>>,
    /// The shadow's blur in dp.
    pub shadow_blur: Option<Property<f64>>,
    /// The shadow's offset `[x, y]` in dp.
    pub shadow_offset: Option<Property<[f64; 2]>>,
}

impl CircleFeaturePaint {
    /// Whether nothing is computed per feature (the layer uses the plain circle format).
    pub fn is_empty(&self) -> bool {
        self.colors().iter().all(|p| p.is_none())
            && self.numbers().iter().all(|p| p.is_none())
            && self.shadow_offset.is_none()
    }

    /// The colours: fill, stroke and shadow.
    fn colors(&self) -> [&Option<Property<Color>>; 3] {
        [&self.color, &self.stroke_color, &self.shadow_color]
    }

    /// The numbers: radius, opacity, stroke width, stroke opacity, blur and shadow blur.
    fn numbers(&self) -> [&Option<Property<f64>>; 6] {
        [&self.radius, &self.opacity, &self.stroke_width, &self.stroke_opacity, &self.blur, &self.shadow_blur]
    }

    /// Calls `f` with the class of every property computed per feature.
    fn classes(&self, mut f: impl FnMut(level_style::EvalClass)) {
        self.colors().into_iter().flatten().for_each(|p| f(p.class()));
        self.numbers().into_iter().flatten().for_each(|p| f(p.class()));
        self.shadow_offset.iter().for_each(|p| f(p.class()));
    }

    /// Calls `f` with the expression of every property computed per feature.
    fn expressions(&self, mut f: impl FnMut(Option<&Expression>)) {
        self.colors().into_iter().flatten().for_each(|p| f(p.expression()));
        self.numbers().into_iter().flatten().for_each(|p| f(p.expression()));
        self.shadow_offset.iter().for_each(|p| f(p.expression()));
    }
}

/// What a style layer builds.
#[derive(Clone, Debug)]
pub enum LayerBuildKind {
    /// Polygons, and their outlines when the layer has an outline colour.
    Fill {
        /// Per-feature fill paint.
        paint: FillFeaturePaint,
        /// The outline, drawn as closed lines along every ring; its per-feature paint (colour, opacity, width).
        outline: Option<LineFeaturePaint>,
    },
    /// Lines, and the outlines of polygons.
    Line {
        /// Joins, caps and miter limit.
        style: LineStyle,
        /// Per-feature line paint.
        paint: LineFeaturePaint,
    },
    /// Labels.
    Symbol(Box<SymbolBuild>),
    /// Circles at points.
    Circle {
        /// Per-feature circle paint.
        paint: CircleFeaturePaint,
        /// The order circles are drawn in within the tile (lower first, so below), when it depends on feature data;
        /// otherwise they keep feature order.
        sort_key: Option<Property<f64>>,
    },
}

/// One style layer to build.
#[derive(Clone, Debug)]
pub struct LayerBuild {
    /// The style layer's index (draw order).
    pub layer: u32,
    /// The MVT layer it reads.
    pub source_layer: String,
    /// Which features it draws; `None` draws them all.
    pub filter: Option<Expression>,
    /// The layer is shown for `min_zoom ≤ zoom < max_zoom`; tiles whose range misses that skip it.
    pub min_zoom: f64,
    /// See [`min_zoom`](Self::min_zoom).
    pub max_zoom: f64,
    /// What it builds.
    pub kind: LayerBuildKind,
}

/// Whether a value of class `class` is computed per feature when tiles are built: it reads feature data, or feature
/// state (which is applied again when it changes, without a rebuild: see [`crate::state`]).
pub(crate) fn per_feature(class: EvalClass) -> bool {
    class.varies_per_feature()
}

/// The property, if it's computed per feature; otherwise it's a per-frame uniform and isn't built.
fn feature_part<T: PropertyType>(property: &Property<T>) -> Option<Property<T>> {
    per_feature(property.class()).then(|| property.clone())
}

impl LayerBuild {
    /// What style layer `layer`, at `index` in its style, builds into its source's tiles, with the style's font stacks
    /// `fonts` (see [`Style::fonts`]). `None` for layers that build nothing from tiles: backgrounds.
    pub fn from_style_layer(index: u32, layer: &Layer, fonts: &BTreeMap<String, Vec<String>>) -> Option<LayerBuild> {
        let kind = match &layer.kind {
            LayerKind::Symbol(symbol) => {
                let stack = symbol.layout.font.as_deref().unwrap_or("default");
                LayerBuildKind::Symbol(Box::new(SymbolBuild {
                    symbol: symbol.clone(),
                    fonts: fonts.get(stack).cloned().unwrap_or_default(),
                }))
            }
            LayerKind::Fill(fill) => {
                let paint = &fill.paint;
                LayerBuildKind::Fill {
                    paint: FillFeaturePaint {
                        color: feature_part(&paint.color),
                        opacity: feature_part(&paint.opacity),
                    },
                    outline: paint.outline_color.as_ref().map(|color| LineFeaturePaint {
                        color: feature_part(color),
                        opacity: feature_part(&paint.opacity),
                        width: feature_part(&paint.outline_width),
                        ..LineFeaturePaint::default()
                    }),
                }
            }
            LayerKind::Line(line) => {
                let (paint, layout) = (&line.paint, &line.layout);
                let join = match layout.join {
                    LineJoin::Miter => GeoJoin::Miter,
                    LineJoin::Bevel => GeoJoin::Bevel,
                    LineJoin::Round => GeoJoin::Round,
                };
                let cap = match layout.cap {
                    LineCap::Butt => GeoCap::Butt,
                    LineCap::Square => GeoCap::Square,
                    LineCap::Round => GeoCap::Round,
                };
                LayerBuildKind::Line {
                    style: LineStyle::new(join, cap).with_miter_limit(layout.miter_limit as f32),
                    paint: LineFeaturePaint {
                        color: feature_part(&paint.color),
                        opacity: feature_part(&paint.opacity),
                        width: feature_part(&paint.width),
                        offset: feature_part(&paint.offset),
                        blur: feature_part(&paint.blur),
                    },
                }
            }
            LayerKind::Circle(circle) => {
                let (paint, shadow) = (&circle.paint, circle.paint.shadow.as_ref());
                LayerBuildKind::Circle {
                    paint: CircleFeaturePaint {
                        radius: feature_part(&paint.radius),
                        color: feature_part(&paint.color),
                        opacity: feature_part(&paint.opacity),
                        stroke_width: feature_part(&paint.stroke_width),
                        stroke_color: feature_part(&paint.stroke_color),
                        stroke_opacity: feature_part(&paint.stroke_opacity),
                        blur: feature_part(&paint.blur),
                        shadow_color: shadow.and_then(|s| feature_part(&s.color)),
                        shadow_blur: shadow.and_then(|s| feature_part(&s.blur)),
                        shadow_offset: shadow.and_then(|s| feature_part(&s.offset)),
                    },
                    // A key that is the same for every feature leaves them in feature order.
                    sort_key: circle.layout.sort_key.as_ref().and_then(feature_part),
                }
            }
            LayerKind::Background(_) => return None,
        };
        Some(LayerBuild {
            layer: index,
            source_layer: layer.source_layer.clone().unwrap_or_default(),
            filter: layer.filter.clone(),
            min_zoom: layer.minzoom,
            max_zoom: layer.maxzoom,
            kind,
        })
    }

    /// What the triangles of the layer's parts with per-frame paint depend on: [the fill, the line or outline].
    fn part_keys(&self) -> [Option<PartKey>; 2] {
        let key = |part, style| PartKey { part, filter: self.filter.clone(), style };
        match &self.kind {
            LayerBuildKind::Fill { paint, outline } => [
                paint.is_empty().then(|| key(Part::Fill, None)),
                outline.as_ref().filter(|o| o.is_empty()).map(|_| key(Part::Outline, Some(LineStyle::default()))),
            ],
            LayerBuildKind::Line { style, paint } => [None, paint.is_empty().then(|| key(Part::Line, Some(*style)))],
            LayerBuildKind::Symbol(_) | LayerBuildKind::Circle { .. } => [None, None],
        }
    }

    /// Whether the layer is shown anywhere in `[zoom, zoom + 1)`.
    fn shown_near(&self, zoom: f64) -> bool {
        self.min_zoom < zoom + 1.0 && self.max_zoom > zoom
    }

    fn properties(&self, mut f: impl FnMut(Option<&Expression>)) {
        f(self.filter.as_ref());
        let mut line = |p: &LineFeaturePaint| {
            f(p.color.as_ref().and_then(Property::expression));
            f(p.opacity.as_ref().and_then(Property::expression));
            f(p.width.as_ref().and_then(Property::expression));
            f(p.offset.as_ref().and_then(Property::expression));
            f(p.blur.as_ref().and_then(Property::expression));
        };
        match &self.kind {
            LayerBuildKind::Fill { paint, outline } => {
                if let Some(outline) = outline {
                    line(outline);
                }
                f(paint.color.as_ref().and_then(Property::expression));
                f(paint.opacity.as_ref().and_then(Property::expression));
            }
            LayerBuildKind::Line { paint, .. } => line(paint),
            LayerBuildKind::Symbol(symbol) => symbol.expressions(&mut f),
            LayerBuildKind::Circle { paint, sort_key } => {
                paint.expressions(&mut f);
                f(sort_key.as_ref().and_then(Property::expression));
            }
        }
    }

    /// Calls `f` with the class of every property of a fill, line or circle layer computed per feature (symbols have
    /// their own).
    fn paint_classes(&self, mut f: impl FnMut(EvalClass)) {
        let mut line = |p: &LineFeaturePaint| {
            p.color.iter().for_each(|p| f(p.class()));
            [&p.opacity, &p.width, &p.offset, &p.blur].into_iter().flatten().for_each(|p| f(p.class()));
        };
        match &self.kind {
            LayerBuildKind::Fill { paint, outline } => {
                outline.iter().for_each(&mut line);
                paint.color.iter().for_each(|p| f(p.class()));
                paint.opacity.iter().for_each(|p| f(p.class()));
            }
            LayerBuildKind::Line { paint, .. } => line(paint),
            LayerBuildKind::Symbol(_) => {}
            LayerBuildKind::Circle { paint, .. } => paint.classes(&mut f),
        }
    }

    /// Whether any per-feature paint also depends on zoom (its two zoom samples are blended per frame).
    pub fn samples_zoom(&self) -> bool {
        if let LayerBuildKind::Symbol(symbol) = &self.kind {
            return symbol.samples_zoom();
        }
        let mut zoom = false;
        self.paint_classes(|class| zoom |= class.depends_on_zoom() && per_feature(class));
        zoom
    }

    /// Whether some of its paint reads feature state: its features' vertices are then repainted when their state
    /// changes (see [`crate::state`]).
    pub fn reads_state(&self) -> bool {
        if let LayerBuildKind::Symbol(symbol) = &self.kind {
            return symbol.reads_state();
        }
        let mut state = false;
        self.paint_classes(|class| state |= class.depends_on_state());
        state
    }

    /// Whether something built depends on the palette's colours, beyond which token a colour picks. `tokens_fit`:
    /// the palette's tokens all have vertex slots.
    fn bakes_palette(&self, tokens_fit: bool) -> bool {
        let color = |p: &Option<Property<Color>>| {
            p.as_ref().is_some_and(|p| match p.palette_use() {
                PaletteUse::None => false,
                PaletteUse::Select => !tokens_fit,
                PaletteUse::Compute => true,
            })
        };
        let number = |p: &Option<Property<f64>>| p.as_ref().is_some_and(Property::uses_palette);
        let line = |p: &LineFeaturePaint| {
            color(&p.color) || [&p.opacity, &p.width, &p.offset, &p.blur].into_iter().any(number)
        };
        self.filter.as_ref().is_some_and(Expression::uses_palette)
            || match &self.kind {
                LayerBuildKind::Fill { paint, outline } => {
                    color(&paint.color) || number(&paint.opacity) || outline.as_ref().is_some_and(line)
                }
                LayerBuildKind::Line { paint, .. } => line(paint),
                LayerBuildKind::Symbol(symbol) => symbol.bakes_palette(),
                LayerBuildKind::Circle { paint, sort_key } => {
                    paint.colors().into_iter().any(color)
                        || paint.numbers().into_iter().any(number)
                        || paint.shadow_offset.as_ref().is_some_and(Property::uses_palette)
                        || sort_key.as_ref().is_some_and(Property::uses_palette)
                }
            }
    }
}

/// What the triangles of a layer part with per-frame paint depend on, besides the source layer: which geometry it
/// takes (the part), which features (the filter), and how lines are stroked. Paint doesn't matter: widths, colours
/// and zoom ranges are applied when drawing. Two layers of a source layer with equal keys draw the same triangles, so
/// a tile builds them once (as MapLibre groups layers by layout).
#[derive(Clone, Debug, PartialEq)]
struct PartKey {
    part: Part,
    filter: Option<Expression>,
    style: Option<LineStyle>,
}

/// What to build for the tiles of one source.
#[derive(Clone, Debug, Default)]
pub struct BuildSpec {
    /// The layers, in any order.
    pub layers: Vec<LayerBuild>,
    /// The current theme's palette. Per-feature colours that pick a token store the token, not its colour (see
    /// `level_geometry::vertex`); the palette's colours only go into tiles that [bake](Self::bakes_palette) them.
    pub palette: Arc<Palette>,
    /// Fonts and the glyph atlas, for symbol layers. Without them, symbol layers build nothing.
    pub symbols: Option<Arc<SymbolResources>>,
    /// The map language, for `localized_name()` (see [`uses_language`](Self::uses_language)).
    pub language: Option<String>,
}

impl BuildSpec {
    /// What the visible layers of `style` that read source `source` build, with `palette` (the shown theme's). Symbol
    /// layers need [`symbols`](Self::symbols) set too.
    pub fn for_source(style: &Style, source: &str, palette: Arc<Palette>) -> BuildSpec {
        let layers = (0u32..)
            .zip(style.layers())
            .filter(|(_, layer)| layer.visible && layer.source.as_deref() == Some(source))
            .filter_map(|(index, layer)| LayerBuild::from_style_layer(index, layer, style.fonts()))
            .collect();
        BuildSpec { layers, palette, symbols: None, language: None }
    }

    /// Whether the tiles depend on the map language (labels showing `localized_name()`), so changing it must rebuild
    /// them.
    pub fn uses_language(&self) -> bool {
        self.layers.iter().any(|layer| matches!(&layer.kind, LayerBuildKind::Symbol(symbol) if symbol.uses_language()))
    }

    /// Whether the tiles show icons, so registering, replacing or removing icons must lay them out again.
    pub fn uses_icons(&self) -> bool {
        self.layers.iter().any(|layer| matches!(&layer.kind, LayerBuildKind::Symbol(symbol) if symbol.uses_icons()))
    }

    /// Whether nothing would be built.
    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    /// Whether the tiles depend on the palette's colours (per-feature colours computed with tokens, like
    /// `mix(@land, @water, rank / 10)`), so a theme switch must rebuild them. Colours that just pick a token don't.
    pub fn bakes_palette(&self) -> bool {
        let tokens_fit = self.palette.len() <= MAX_PALETTE_TOKENS;
        self.layers.iter().any(|layer| layer.bakes_palette(tokens_fit))
    }

    /// Whether some per-feature paint depends on zoom too. Tiles shown beyond the source's maximum zoom are then
    /// rebuilt for each whole zoom level, so the samples stay exact.
    pub fn samples_zoom(&self) -> bool {
        self.layers.iter().any(LayerBuild::samples_zoom)
    }
}

/// The vertex format of a mesh.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MeshKind {
    /// `[i16; 2]` positions.
    Fill,
    /// [`FillPaintVertex`].
    FillPaint,
    /// [`LineVertex`].
    Line,
    /// [`LinePaintVertex`].
    LinePaint,
    /// [`CircleVertex`].
    Circle,
    /// [`CirclePaintVertex`].
    CirclePaint,
}

/// Which part of a style layer a range draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Part {
    /// A fill layer's polygons.
    Fill,
    /// A fill layer's outlines.
    Outline,
    /// A line layer's lines.
    Line,
    /// A circle layer's circles.
    Circle,
}

/// One part of one style layer in a tile's buffers. Layers that draw the same triangles share a range (see the
/// module docs): ranges in a mesh are either equal or disjoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerRange {
    /// The style layer's index.
    pub layer: u32,
    /// Which part of it.
    pub part: Part,
    /// The buffers it's in.
    pub kind: MeshKind,
    /// Its range of that mesh's index buffer.
    pub indices: Range<u32>,
}

/// Vertices of any format and their indices (absolute within the vertices).
#[derive(Clone, Debug, PartialEq)]
pub struct Buffers<V> {
    /// Vertices.
    pub vertices: Vec<V>,
    /// Triangle list.
    pub indices: Vec<u32>,
}

impl<V> Default for Buffers<V> {
    fn default() -> Self {
        Self { vertices: Vec::new(), indices: Vec::new() }
    }
}

/// A tile's built geometry: a buffer pair per vertex format, and each layer part's index range; and its labels.
#[derive(Debug, Default)]
pub struct TileBuckets {
    /// Fills with per-frame paint.
    pub fill: FillBuffers,
    /// Fills with per-feature paint.
    pub fill_paint: Buffers<FillPaintVertex>,
    /// Lines and outlines with per-frame paint.
    pub line: LineBuffers,
    /// Lines and outlines with per-feature paint.
    pub line_paint: Buffers<LinePaintVertex>,
    /// Circles with per-frame paint.
    pub circle: Buffers<CircleVertex>,
    /// Circles with per-feature paint.
    pub circle_paint: Buffers<CirclePaintVertex>,
    /// Layer parts with triangles, sorted by layer, then part.
    pub layers: Vec<LayerRange>,
    /// The labels of symbol layers.
    pub symbols: TileSymbols,
    /// Where the features of layers whose paint reads feature state are in the paint buffers, so a state change can
    /// repaint them (see [`crate::state`]). Only features with an id are listed: the others can't have state.
    pub state: Vec<StateFeature>,
    /// Features that failed to decode or tessellate (skipped, not fatal).
    pub skipped_features: u32,
}

impl TileBuckets {
    /// Bytes of vertex and index data.
    pub fn bytes(&self) -> usize {
        size_of_val(self.fill.vertices.as_slice())
            + size_of_val(self.fill_paint.vertices.as_slice())
            + size_of_val(self.line.vertices.as_slice())
            + size_of_val(self.line_paint.vertices.as_slice())
            + size_of_val(self.circle.vertices.as_slice())
            + size_of_val(self.circle_paint.vertices.as_slice())
            + 4 * (self.fill.indices.len()
                + self.fill_paint.indices.len()
                + self.line.indices.len()
                + self.line_paint.indices.len()
                + self.circle.indices.len()
                + self.circle_paint.indices.len())
    }

    /// Whether there is nothing to draw.
    pub fn is_empty(&self) -> bool {
        self.layers.is_empty() && self.symbols.is_empty()
    }

    fn index_len(&self, kind: MeshKind) -> u32 {
        (match kind {
            MeshKind::Fill => self.fill.indices.len(),
            MeshKind::FillPaint => self.fill_paint.indices.len(),
            MeshKind::Line => self.line.indices.len(),
            MeshKind::LinePaint => self.line_paint.indices.len(),
            MeshKind::Circle => self.circle.indices.len(),
            MeshKind::CirclePaint => self.circle_paint.indices.len(),
        }) as u32
    }
}

/// Why a tile couldn't be built at all.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// The tile's framing is broken.
    #[error("malformed tile: {0}")]
    Tile(#[from] level_mvt::Error),
}

/// A feature as the style's expressions see it. Property keys the layer's expressions read are looked up in the MVT
/// layer's key table once per layer, so a lookup is a short scan and no string compare against the whole table.
pub(crate) struct MvtFeature<'f, 'l, 'a> {
    pub(crate) feature: &'f Feature<'l, 'a>,
    pub(crate) keys: &'f [(String, Option<u32>)],
}

impl FeatureAccess for MvtFeature<'_, '_, '_> {
    fn property(&self, key: &str) -> Option<Value<'_>> {
        let value = match self.keys.iter().find(|(k, _)| k == key) {
            Some((_, index)) => self.feature.property_by_index((*index)?),
            None => self.feature.property(key),
        }?;
        Some(match value {
            level_mvt::Value::String(s) => Value::String(Cow::Borrowed(s)),
            level_mvt::Value::Bool(b) => Value::Bool(b),
            number => Value::Number(number.as_f64().unwrap_or(0.0)),
        })
    }

    fn id(&self) -> Option<Value<'_>> {
        self.feature.id().map(|id| Value::Number(id as f64))
    }

    fn geometry_type(&self) -> GeometryType {
        match self.feature.geom_type() {
            GeomType::Point => GeometryType::Point,
            GeomType::LineString => GeometryType::Line,
            _ => GeometryType::Polygon,
        }
    }
}

/// The context a feature's values are computed in: at `zoom`, with its state if it has any.
pub(crate) fn feature_context<'a>(
    palette: &'a Palette,
    zoom: f64,
    feature: &'a dyn FeatureAccess,
    state: Option<&'a dyn StateAccess>,
) -> EvalContext<'a> {
    let cx = EvalContext::new(palette).with_zoom(zoom).with_feature(feature);
    match state {
        Some(state) => cx.with_state(state),
        None => cx,
    }
}

impl Sampler<'_, Color> {
    /// Like [`sample`](Self::sample), keeping palette tokens chosen as a whole as tokens.
    pub(crate) fn sample_palette(
        &self,
        palette: &Palette,
        feature: &dyn FeatureAccess,
        state: Option<&dyn StateAccess>,
    ) -> [PaletteColor; 2] {
        let at = |zoom| self.property.eval_palette_color(&feature_context(palette, zoom, feature, state));
        let lower = at(self.zooms[0]);
        let upper = if self.zooms[1] == self.zooms[0] { lower } else { at(self.zooms[1]) };
        [lower, upper]
    }
}

/// Samples a per-feature property at the two zoom stops of a tile's range.
pub(crate) struct Sampler<'p, T: PropertyType> {
    property: &'p Property<T>,
    zooms: [f64; 2],
}

impl<'p, T: PropertyType> Sampler<'p, T> {
    pub(crate) fn new(property: &'p Property<T>, zoom: f64) -> Self {
        let zooms = if property.class().depends_on_zoom() {
            let stops = property.zoom_stops(zoom, zoom + 1.0);
            [stops.lower, stops.upper]
        } else {
            [zoom, zoom]
        };
        Self { property, zooms }
    }

    pub(crate) fn sample(
        &self,
        palette: &Palette,
        feature: &dyn FeatureAccess,
        state: Option<&dyn StateAccess>,
    ) -> [T; 2] {
        let at = |zoom| self.property.eval(&feature_context(palette, zoom, feature, state));
        let lower = at(self.zooms[0]);
        let upper = if self.zooms[1] == self.zooms[0] { lower.clone() } else { at(self.zooms[1]) };
        [lower, upper]
    }
}

/// Per-feature colours of a vertex at both stops: colour × opacity as bytes, and the palette slot each multiplies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VertexColors {
    pub(crate) color: [[u8; 4]; 2],
    pub(crate) token: [u16; 2],
}

/// Colour × opacity at both stops. Missing properties are neutral (white, opaque). A palette token chosen as a whole
/// becomes a slot with a white colour (the renderer multiplies in the token's colour of the moment); the rare token
/// past [`MAX_PALETTE_TOKENS`] is baked in.
pub(crate) fn colors(
    color: Option<&Sampler<'_, Color>>,
    opacity: Option<&Sampler<'_, f64>>,
    palette: &Palette,
    feature: &dyn FeatureAccess,
    state: Option<&dyn StateAccess>,
) -> VertexColors {
    let white = PaletteColor::Color(Color::WHITE);
    let colors = color.map_or([white, white], |s| s.sample_palette(palette, feature, state));
    let opacities = opacity.map_or([1.0, 1.0], |s| s.sample(palette, feature, state));
    let mut out = VertexColors { color: [[255; 4]; 2], token: [0; 2] };
    for i in 0..2 {
        let (c, token) = match colors[i] {
            PaletteColor::Color(c) => (c, 0),
            PaletteColor::Token(t) => match palette_slot(t) {
                Some(slot) => (Color::WHITE, slot),
                None => (colors[i].resolve(palette), 0),
            },
        };
        let alpha = c.to_array()[3] * opacities[i].clamp(0.0, 1.0) as f32;
        out.color[i] = c.with_alpha(alpha).to_rgba8();
        out.token[i] = token;
    }
    out
}

/// Samplers for one layer's per-feature line paint.
pub(crate) struct LineSamplers<'p> {
    color: Option<Sampler<'p, Color>>,
    opacity: Option<Sampler<'p, f64>>,
    width: Option<Sampler<'p, f64>>,
    offset: Option<Sampler<'p, f64>>,
    blur: Option<Sampler<'p, f64>>,
}

impl<'p> LineSamplers<'p> {
    pub(crate) fn new(paint: &'p LineFeaturePaint, zoom: f64) -> Self {
        Self {
            color: paint.color.as_ref().map(|p| Sampler::new(p, zoom)),
            opacity: paint.opacity.as_ref().map(|p| Sampler::new(p, zoom)),
            width: paint.width.as_ref().map(|p| Sampler::new(p, zoom)),
            offset: paint.offset.as_ref().map(|p| Sampler::new(p, zoom)),
            blur: paint.blur.as_ref().map(|p| Sampler::new(p, zoom)),
        }
    }

    /// The per-feature part of a [`LinePaintVertex`], with neutral values for per-frame properties.
    pub(crate) fn vertex(
        &self,
        palette: &Palette,
        feature: &dyn FeatureAccess,
        state: Option<&dyn StateAccess>,
    ) -> LinePaintVertex {
        let dp = |s: &Option<Sampler<'_, f64>>| s.as_ref().map(|s| s.sample(palette, feature, state));
        let VertexColors { color, token } = colors(self.color.as_ref(), self.opacity.as_ref(), palette, feature, state);
        LinePaintVertex {
            line: LineVertex::default(),
            color,
            width: dp(&self.width).map_or([16, 16], |w| w.map(dp_u16)),
            offset: dp(&self.offset).map_or([0, 0], |o| o.map(dp_i16)),
            blur: dp(&self.blur).map_or([0, 0], |b| b.map(dp_u16)),
            token,
        }
    }
}

/// Samplers for one layer's per-feature circle paint.
pub(crate) struct CircleSamplers<'p> {
    radius: Option<Sampler<'p, f64>>,
    color: Option<Sampler<'p, Color>>,
    opacity: Option<Sampler<'p, f64>>,
    stroke_width: Option<Sampler<'p, f64>>,
    stroke_color: Option<Sampler<'p, Color>>,
    stroke_opacity: Option<Sampler<'p, f64>>,
    blur: Option<Sampler<'p, f64>>,
    shadow_color: Option<Sampler<'p, Color>>,
    shadow_blur: Option<Sampler<'p, f64>>,
    shadow_offset: Option<Sampler<'p, [f64; 2]>>,
}

impl<'p> CircleSamplers<'p> {
    pub(crate) fn new(paint: &'p CircleFeaturePaint, zoom: f64) -> Self {
        let number = |p: &'p Option<Property<f64>>| p.as_ref().map(|p| Sampler::new(p, zoom));
        let color = |p: &'p Option<Property<Color>>| p.as_ref().map(|p| Sampler::new(p, zoom));
        Self {
            radius: number(&paint.radius),
            color: color(&paint.color),
            opacity: number(&paint.opacity),
            stroke_width: number(&paint.stroke_width),
            stroke_color: color(&paint.stroke_color),
            stroke_opacity: number(&paint.stroke_opacity),
            blur: number(&paint.blur),
            shadow_color: color(&paint.shadow_color),
            shadow_blur: number(&paint.shadow_blur),
            shadow_offset: paint.shadow_offset.as_ref().map(|p| Sampler::new(p, zoom)),
        }
    }

    /// The per-feature part of a [`CirclePaintVertex`], with neutral values for per-frame properties. A circle is
    /// usually a feature's only geometry, so only the properties that are per feature are worked out here (a feature's
    /// colours are 30 roundings).
    pub(crate) fn vertex(
        &self,
        palette: &Palette,
        feature: &dyn FeatureAccess,
        state: Option<&dyn StateAccess>,
    ) -> CirclePaintVertex {
        let mut vertex = CirclePaintVertex {
            color: [[255; 4]; 2],
            stroke_color: [[255; 4]; 2],
            shadow_color: [[255; 4]; 2],
            radius: [16, 16],
            stroke_width: [16, 16],
            ..CirclePaintVertex::default()
        };
        let sample = |s: &Sampler<'_, f64>| s.sample(palette, feature, state);
        if self.color.is_some() || self.opacity.is_some() {
            let VertexColors { color, token } =
                colors(self.color.as_ref(), self.opacity.as_ref(), palette, feature, state);
            (vertex.color, vertex.token) = (color, token);
        }
        if self.stroke_color.is_some() || self.stroke_opacity.is_some() {
            let stroke = colors(self.stroke_color.as_ref(), self.stroke_opacity.as_ref(), palette, feature, state);
            (vertex.stroke_color, vertex.stroke_token) = (stroke.color, stroke.token);
        }
        if self.shadow_color.is_some() {
            let shadow = colors(self.shadow_color.as_ref(), None, palette, feature, state);
            (vertex.shadow_color, vertex.shadow_token) = (shadow.color, shadow.token);
        }
        if let Some(radius) = &self.radius {
            vertex.radius = sample(radius).map(dp_u16);
        }
        if let Some(width) = &self.stroke_width {
            vertex.stroke_width = sample(width).map(dp_u16);
        }
        if let Some(blur) = &self.blur {
            vertex.blur = sample(blur).map(fraction_u16);
        }
        if let Some(blur) = &self.shadow_blur {
            vertex.shadow_blur = sample(blur).map(dp_u16);
        }
        if let Some(offset) = &self.shadow_offset {
            vertex.shadow_offset = offset.sample(palette, feature, state).map(|xy| xy.map(dp_i16));
        }
        vertex
    }
}

/// A circle waiting to be written, while a layer's circles are sorted.
#[derive(Clone, Copy, Debug)]
struct PendingCircle {
    /// The feature's sort key.
    key: f64,
    /// The centre in tile units.
    pos: [i16; 2],
    /// Its feature's paint, in `Builder::circle_paint` (with per-feature paint).
    paint: u32,
    /// Its feature's id, when the layer reads feature state (see [`TileBuckets::state`]).
    id: Option<u64>,
    /// Its feature's position in the tile layer.
    feature: u32,
}

/// Reusable scratch memory for building tiles. Keep one per worker thread.
#[derive(Debug, Default)]
pub struct Builder {
    fill: FillTessellator,
    line: LineTessellator,
    pub(crate) geometry: Geometry,
    pub(crate) scaled: Vec<[i32; 2]>,
    pub(crate) rings: Vec<Range<usize>>,
    scratch_fill: FillBuffers,
    scratch_line: LineBuffers,
    circles: Vec<PendingCircle>,
    /// Per-feature paint of the pending circles' features.
    circle_paint: Vec<CirclePaintVertex>,
    pub(crate) symbols: SymbolScratch,
}

impl Builder {
    /// Creates a builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// [`build_at`](Self::build_at) for a tile shown at its own zoom `zoom` (a whole number).
    ///
    /// # Errors
    /// As [`build_at`](Self::build_at).
    pub fn build(&mut self, spec: &BuildSpec, bytes: &[u8], zoom: f64) -> Result<TileBuckets, BuildError> {
        self.build_at(spec, bytes, zoom.clamp(0.0, 255.0) as u8, zoom)
    }

    /// Builds the buckets `spec` asks for from the (inflated) MVT bytes of a tile of zoom `tile_zoom`, for evaluation
    /// zoom `zoom` (a whole number: the tile's zoom, or the zoom level an over-zoomed tile is shown at). Labels are
    /// sized for that zoom: an over-zoomed tile is shown larger, so they take up fewer of its units.
    ///
    /// # Errors
    /// Only when the tile as a whole can't be read. Bad layers and features are skipped (and counted).
    pub fn build_at(
        &mut self,
        spec: &BuildSpec,
        bytes: &[u8],
        tile_zoom: u8,
        zoom: f64,
    ) -> Result<TileBuckets, BuildError> {
        self.build_with_states(spec, bytes, tile_zoom, zoom, None)
    }

    /// [`build_at`](Self::build_at), with the feature state of the tile's source: paint that reads `state` sees each
    /// feature's own, by its id (none without `states`).
    ///
    /// # Errors
    /// As [`build_at`](Self::build_at).
    pub fn build_with_states(
        &mut self,
        spec: &BuildSpec,
        bytes: &[u8],
        tile_zoom: u8,
        zoom: f64,
        states: Option<&StateTable>,
    ) -> Result<TileBuckets, BuildError> {
        let tile = Tile::parse(bytes)?;
        let mut out = TileBuckets::default();

        // Layers grouped by source layer, so each source layer is decoded once.
        let mut layers: Vec<&LayerBuild> = spec.layers.iter().filter(|l| l.shown_near(zoom)).collect();
        layers.sort_by(|a, b| a.source_layer.cmp(&b.source_layer).then(a.layer.cmp(&b.layer)));
        let mut i = 0;
        while i < layers.len() {
            let name = &layers[i].source_layer;
            let group_end = i + layers[i..].iter().take_while(|l| &l.source_layer == name).count();
            let group = &layers[i..group_end];
            i = group_end;
            let mvt = match tile.layer(name) {
                Ok(Some(layer)) => layer,
                Ok(None) => continue,
                Err(e) => {
                    log::debug!("skipping malformed layer {name}: {e}");
                    out.skipped_features += 1;
                    continue;
                }
            };
            let keys = key_indices(&mvt, group);
            let scale = f64::from(EXTENT) / f64::from(mvt.extent());
            // Parts built so far, for layers that draw the same triangles (road casings and fills, typically).
            let mut built: Vec<(PartKey, Option<Range<u32>>)> = Vec::new();
            for layer in group {
                if let LayerBuildKind::Symbol(symbol) = &layer.kind {
                    self.build_symbols(layer, symbol, &mvt, &keys, scale, zoom, tile_zoom, spec, states, &mut out);
                    continue;
                }
                if let LayerBuildKind::Circle { .. } = &layer.kind {
                    self.build_circles(layer, &mvt, &keys, scale, zoom, &spec.palette, states, &mut out);
                    continue;
                }
                let shapes = layer.part_keys();
                let reuse = shapes.each_ref().map(|shape| {
                    let shape = shape.as_ref()?;
                    built.iter().find(|(key, _)| key == shape).map(|(_, range)| range.clone())
                });
                self.build_layer(layer, &mvt, &keys, scale, zoom, &spec.palette, states, &reuse, &mut out);
                for (shape, reused) in shapes.into_iter().zip(&reuse) {
                    if let (Some(shape), None) = (shape, reused) {
                        let range = out.layers.iter().rev().find(|r| r.layer == layer.layer && r.part == shape.part);
                        built.push((shape, range.map(|r| r.indices.clone())));
                    }
                }
            }
        }
        out.layers.sort_by_key(|range| (range.layer, range.part));
        out.state.sort_by_key(|feature| (feature.key, feature.layer, feature.part));
        // Source layers were built in name order: put the labels back in layer order, keeping feature order.
        out.symbols.symbols.sort_by_key(|symbol| symbol.layer);
        self.resolve_glyphs(spec, &mut out.symbols);
        Ok(out)
    }

    /// Builds one layer into `out`. `reuse`, for the fill part and the line (or outline) part: the range of an
    /// identical part built before (`None` inside when it came out empty), drawn again instead of rebuilt.
    #[allow(clippy::too_many_arguments)]
    fn build_layer(
        &mut self,
        layer: &LayerBuild,
        mvt: &level_mvt::Layer<'_>,
        keys: &[(String, Option<u32>)],
        scale: f64,
        zoom: f64,
        palette: &Palette,
        states: Option<&StateTable>,
        reuse: &[Option<Option<Range<u32>>>; 2],
        out: &mut TileBuckets,
    ) {
        // What this layer writes, and where each part starts.
        let (fill_kind, line_kind, fill_samplers, line_samplers) = match &layer.kind {
            LayerBuildKind::Fill { paint, outline } => (
                Some(if paint.is_empty() { MeshKind::Fill } else { MeshKind::FillPaint }),
                outline.as_ref().map(|o| if o.is_empty() { MeshKind::Line } else { MeshKind::LinePaint }),
                Some((
                    paint.color.as_ref().map(|p| Sampler::new(p, zoom)),
                    paint.opacity.as_ref().map(|p| Sampler::new(p, zoom)),
                )),
                outline.as_ref().map(|o| LineSamplers::new(o, zoom)),
            ),
            LayerBuildKind::Line { paint, .. } => (
                None,
                Some(if paint.is_empty() { MeshKind::Line } else { MeshKind::LinePaint }),
                None,
                Some(LineSamplers::new(paint, zoom)),
            ),
            // Built by `build_symbols` and `build_circles`.
            LayerBuildKind::Symbol(_) | LayerBuildKind::Circle { .. } => return,
        };
        let line_style = match &layer.kind {
            // Outlines: thin closed rings; miter joins keep polygon corners sharp.
            LayerBuildKind::Fill { .. } | LayerBuildKind::Symbol(_) | LayerBuildKind::Circle { .. } => {
                LineStyle::default()
            }
            LayerBuildKind::Line { style, .. } => *style,
        };
        let [reuse_fill, reuse_line] = reuse;
        let (all_fill, all_line) = (fill_kind, line_kind);
        let fill_kind = fill_kind.filter(|_| reuse_fill.is_none());
        let line_kind = line_kind.filter(|_| reuse_line.is_none());
        let fill_start = fill_kind.map(|k| out.index_len(k));
        let line_start = line_kind.map(|k| out.index_len(k));

        let reads_state = layer.reads_state();
        let line_part = if matches!(layer.kind, LayerBuildKind::Fill { .. }) { Part::Outline } else { Part::Line };
        let features = if fill_kind.is_some() || line_kind.is_some() { Some(mvt.features()) } else { None };
        for (index, feature) in features.into_iter().flatten().enumerate() {
            let Ok(feature) = feature else {
                out.skipped_features += 1;
                continue;
            };
            let geom_type = feature.geom_type();
            let wanted = match layer.kind {
                LayerBuildKind::Fill { .. } => geom_type == GeomType::Polygon,
                LayerBuildKind::Line { .. } => matches!(geom_type, GeomType::LineString | GeomType::Polygon),
                LayerBuildKind::Symbol(_) | LayerBuildKind::Circle { .. } => false,
            };
            if !wanted {
                continue;
            }
            let access = MvtFeature { feature: &feature, keys };
            if let Some(filter) = &layer.filter {
                let cx = EvalContext::new(palette).with_zoom(zoom).with_feature(&access);
                if filter.eval_bool(&cx) != Some(true) {
                    continue;
                }
            }
            if feature.geometry(&mut self.geometry).is_err() {
                out.skipped_features += 1;
                continue;
            }
            self.rescale(scale);
            // A feature with an id can have state; its vertices are listed so a state change can repaint them.
            let id = feature.id().filter(|_| reads_state);
            let state = id.and_then(|id| states?.get(&id)).map(|s| s as &dyn StateAccess);
            let record = |out: &mut TileBuckets, part, kind, vertices: Range<usize>| {
                if let Some(key) = id
                    && !vertices.is_empty()
                {
                    let vertices = vertices.start as u32..vertices.end as u32;
                    out.state.push(StateFeature {
                        layer: layer.layer,
                        part,
                        kind,
                        key,
                        feature: index as u32,
                        vertices,
                    });
                }
            };
            let mut ok = true;
            if let (Some(kind), Some((color, opacity))) = (fill_kind, &fill_samplers) {
                ok &= match kind {
                    MeshKind::FillPaint => {
                        let colors = colors(color.as_ref(), opacity.as_ref(), palette, &access, state);
                        let first = out.fill_paint.vertices.len();
                        let ok = self.add_polygons_paint(colors, &mut out.fill_paint);
                        record(out, Part::Fill, kind, first..out.fill_paint.vertices.len());
                        ok
                    }
                    _ => self.add_polygons(&mut out.fill),
                };
            }
            if let (Some(kind), Some(samplers)) = (line_kind, &line_samplers) {
                let closed_rings = geom_type == GeomType::Polygon;
                match kind {
                    MeshKind::LinePaint => {
                        let paint = samplers.vertex(palette, &access, state);
                        let first = out.line_paint.vertices.len();
                        self.add_lines_paint(closed_rings, &line_style, paint, &mut out.line_paint);
                        record(out, line_part, kind, first..out.line_paint.vertices.len());
                    }
                    _ => self.add_lines(closed_rings, &line_style, &mut out.line),
                }
            }
            if !ok {
                out.skipped_features += 1;
            }
        }

        let mut push = |part, kind: Option<MeshKind>, start: Option<u32>, reused: &Option<Option<Range<u32>>>| {
            let Some(kind) = kind else { return };
            let indices = match (reused, start) {
                (Some(range), _) => range.clone(),
                (None, Some(start)) => Some(start..out.index_len(kind)),
                (None, None) => None,
            };
            if let Some(indices) = indices.filter(|r| !r.is_empty()) {
                out.layers.push(LayerRange { layer: layer.layer, part, kind, indices });
            }
        };
        match layer.kind {
            LayerBuildKind::Fill { .. } => {
                push(Part::Fill, all_fill, fill_start, reuse_fill);
                push(Part::Outline, all_line, line_start, reuse_line);
            }
            LayerBuildKind::Line { .. } => push(Part::Line, all_line, line_start, reuse_line),
            LayerBuildKind::Symbol(_) | LayerBuildKind::Circle { .. } => {}
        }
    }

    /// Builds a circle layer's circles into `out`: a quad per point of its point features inside the tile's extent,
    /// ordered by sort key, then feature order.
    #[allow(clippy::too_many_arguments)]
    fn build_circles(
        &mut self,
        layer: &LayerBuild,
        mvt: &level_mvt::Layer<'_>,
        keys: &[(String, Option<u32>)],
        scale: f64,
        zoom: f64,
        palette: &Palette,
        states: Option<&StateTable>,
        out: &mut TileBuckets,
    ) {
        let LayerBuildKind::Circle { paint, sort_key } = &layer.kind else { return };
        let samplers = (!paint.is_empty()).then(|| CircleSamplers::new(paint, zoom));
        let reads_state = layer.reads_state();
        let extent = i64::from(mvt.extent());
        let inside = |v: i32| (0..extent).contains(&i64::from(v));
        self.circles.clear();
        self.circle_paint.clear();
        for (index, feature) in mvt.features().enumerate() {
            let Ok(feature) = feature else {
                out.skipped_features += 1;
                continue;
            };
            if feature.geom_type() != GeomType::Point {
                continue;
            }
            let id = feature.id().filter(|_| reads_state);
            let state = id.and_then(|id| states?.get(&id)).map(|s| s as &dyn StateAccess);
            let access = MvtFeature { feature: &feature, keys };
            let cx = EvalContext::new(palette).with_zoom(zoom).with_feature(&access);
            if let Some(filter) = &layer.filter
                && filter.eval_bool(&cx) != Some(true)
            {
                continue;
            }
            if feature.geometry(&mut self.geometry).is_err() {
                out.skipped_features += 1;
                continue;
            }
            // Points in the tile's buffer belong to the neighbouring tile, which builds them. Checked in the layer's
            // own units, before rounding to the tile extent could move a point across the edge.
            let first = self.circles.len();
            let paint_index = self.circle_paint.len() as u32;
            let key = sort_key.as_ref().map_or(0.0, |key| key.eval(&cx));
            for &[x, y] in self.geometry.points() {
                if inside(x) && inside(y) {
                    // Within the extent, so within 0..=EXTENT: exact in i16.
                    let pos = [x, y].map(|v| (f64::from(v) * scale).round() as i16);
                    self.circles.push(PendingCircle { key, pos, paint: paint_index, id, feature: index as u32 });
                }
            }
            if let Some(samplers) = &samplers
                && self.circles.len() > first
            {
                self.circle_paint.push(samplers.vertex(palette, &access, state));
            }
        }
        if sort_key.is_some() {
            // Stable: equal keys keep feature order.
            self.circles.sort_by(|a, b| a.key.total_cmp(&b.key));
        }

        let kind = if samplers.is_some() { MeshKind::CirclePaint } else { MeshKind::Circle };
        let start = out.index_len(kind);
        let quad = |base: usize| CircleVertex::QUAD_INDICES.map(|i| base as u32 + i);
        match kind {
            MeshKind::CirclePaint => {
                let buffers = &mut out.circle_paint;
                buffers.vertices.reserve(4 * self.circles.len());
                buffers.indices.reserve(6 * self.circles.len());
                for circle in &self.circles {
                    let paint = self.circle_paint[circle.paint as usize];
                    let first = buffers.vertices.len();
                    buffers.indices.extend(quad(first));
                    buffers
                        .vertices
                        .extend(CircleVertex::quad(circle.pos).map(|circle| CirclePaintVertex { circle, ..paint }));
                    if let Some(key) = circle.id {
                        let vertices = first as u32..buffers.vertices.len() as u32;
                        let (layer, feature) = (layer.layer, circle.feature);
                        let part = Part::Circle;
                        out.state.push(StateFeature { layer, part, kind, key, feature, vertices });
                    }
                }
            }
            _ => {
                let buffers = &mut out.circle;
                buffers.vertices.reserve(4 * self.circles.len());
                buffers.indices.reserve(6 * self.circles.len());
                for circle in &self.circles {
                    buffers.indices.extend(quad(buffers.vertices.len()));
                    buffers.vertices.extend(CircleVertex::quad(circle.pos));
                }
            }
        }
        let end = out.index_len(kind);
        if end > start {
            out.layers.push(LayerRange { layer: layer.layer, part: Part::Circle, kind, indices: start..end });
        }
    }

    /// Rescales the decoded geometry into [`EXTENT`] units (into `scaled`/`rings`), or records its parts as they
    /// are when the layer already uses the extent.
    pub(crate) fn rescale(&mut self, scale: f64) {
        self.scaled.clear();
        self.rings.clear();
        let exact = (scale - 1.0).abs() < f64::EPSILON;
        for part in self.geometry.lines() {
            let start = self.scaled.len();
            if exact {
                self.scaled.extend_from_slice(part);
            } else {
                self.scaled.extend(
                    part.iter()
                        .map(|&[x, y]| [(f64::from(x) * scale).round() as i32, (f64::from(y) * scale).round() as i32]),
                );
            }
            self.rings.push(start..self.scaled.len());
        }
    }

    /// Triangulates the decoded polygons into `out`. Returns `false` if any failed.
    fn add_polygons(&mut self, out: &mut FillBuffers) -> bool {
        let mut ok = true;
        let mut first_ring = 0;
        // Polygons partition the parts in order: each polygon's rings are the next parts (see `Geometry`).
        for &end in self.geometry.polygon_ends() {
            let end = (end as usize).min(self.rings.len());
            let rings: smallvec::SmallVec<[&[[i32; 2]]; 4]> =
                self.rings[first_ring.min(end)..end].iter().map(|r| &self.scaled[r.clone()]).collect();
            first_ring = end;
            if !rings.is_empty() {
                ok &= self.fill.tessellate(&rings, out).is_ok();
            }
        }
        ok
    }

    fn add_polygons_paint(&mut self, colors: VertexColors, out: &mut Buffers<FillPaintVertex>) -> bool {
        self.scratch_fill.clear();
        let mut scratch = std::mem::take(&mut self.scratch_fill);
        let ok = self.add_polygons(&mut scratch);
        let base = out.vertices.len() as u32;
        let VertexColors { color, token } = colors;
        out.vertices.extend(scratch.vertices.iter().map(|&pos| FillPaintVertex { pos, color, token }));
        out.indices.extend(scratch.indices.iter().map(|&i| base + i));
        self.scratch_fill = scratch;
        ok
    }

    /// Extrudes every part of the decoded geometry (closed rings for polygons) into `out`.
    fn add_lines(&mut self, closed: bool, style: &LineStyle, out: &mut LineBuffers) {
        for ring in &self.rings {
            self.line.tessellate(&self.scaled[ring.clone()], closed, style, out);
        }
    }

    fn add_lines_paint(
        &mut self,
        closed: bool,
        style: &LineStyle,
        paint: LinePaintVertex,
        out: &mut Buffers<LinePaintVertex>,
    ) {
        self.scratch_line.clear();
        let mut scratch = std::mem::take(&mut self.scratch_line);
        self.add_lines(closed, style, &mut scratch);
        let base = out.vertices.len() as u32;
        out.vertices.extend(scratch.vertices.iter().map(|&line| LinePaintVertex { line, ..paint }));
        out.indices.extend(scratch.indices.iter().map(|&i| base + i));
        self.scratch_line = scratch;
    }
}

/// Where each property key the group's expressions read sits in the MVT layer's key table.
fn key_indices(mvt: &level_mvt::Layer<'_>, group: &[&LayerBuild]) -> Vec<(String, Option<u32>)> {
    let mut keys: Vec<(String, Option<u32>)> = Vec::new();
    for layer in group {
        layer.properties(|expression| {
            if let Some(expression) = expression {
                expression.for_each_property_key(|key| {
                    if !keys.iter().any(|(k, _)| k == key) {
                        keys.push((key.to_owned(), mvt.key_index(key)));
                    }
                });
            }
        });
    }
    keys
}
