//! Styles: Level Style documents (`docs/STYLE.md`), and how the runtime prepares one for building tiles and drawing.
//!
//! A style is split by evaluation class (`docs/STYLE.md` §10): paint that varies per feature is built into the tiles'
//! vertices (see `level_core::bucket`), and everything else is evaluated once per frame into uniforms here
//! ([`CompiledStyle::uniforms`]), with the palette of the current theme, or a blend of two during a theme switch.

use std::sync::{Arc, OnceLock};

use level_core::bucket::{BuildSpec, LayerBuild, LayerBuildKind};
use level_core::symbol::SymbolResources;
use level_geo::{CubicBezier, Easing};
use level_render::{CirclePaint, CircleShadow, Dash, FillPaint, LinePaint};
use level_style::{
    Color, Diagnostic, EvalContext, Layer, LayerKind, LineCap, Palette, Property, PropertyType, Source, Style,
    StyleError, TileSource as StyleTiles,
};

/// A parsed and validated Level Style document, and the theme to show it in. Cheap to clone.
#[derive(Clone, Debug)]
pub struct MapStyle {
    document: Arc<Style>,
    theme: Option<String>,
}

impl MapStyle {
    /// Parses a Level Style document (JSONC). Every problem is reported at once in the error.
    ///
    /// # Errors
    /// When the document has errors; warnings alone don't fail (see [`warnings`](Self::warnings)).
    pub fn from_jsonc(text: &str) -> Result<Self, StyleError> {
        Ok(Self { document: Arc::new(Style::from_jsonc(text)?), theme: None })
    }

    /// Level Light: a quiet, neutral base map for OpenFreeMap's OpenMapTiles data.
    pub fn light() -> Self {
        static LIGHT: OnceLock<MapStyle> = OnceLock::new();
        LIGHT
            .get_or_init(|| {
                MapStyle::from_jsonc(include_str!("../../../styles/level-light.jsonc"))
                    .unwrap_or_else(|e| panic!("the built-in Level Light style is invalid:\n{e}"))
            })
            .clone()
    }

    /// Level Dark: Level Light in its `dark` theme.
    pub fn dark() -> Self {
        Self::light().with_theme(Some("dark"))
    }

    /// This style shown in `theme` (`None`: the base palette). Unknown themes show the base palette.
    #[must_use]
    pub fn with_theme(mut self, theme: Option<&str>) -> Self {
        self.theme = theme.map(str::to_owned);
        self
    }

    /// The theme it's shown in.
    pub fn theme(&self) -> Option<&str> {
        self.theme.as_deref()
    }

    /// The document.
    pub fn document(&self) -> &Style {
        &self.document
    }

    /// Warnings from parsing (unknown keys and the like).
    pub fn warnings(&self) -> &[Diagnostic] {
        self.document.warnings()
    }

    /// The document, shared.
    pub(crate) fn shared_document(&self) -> &Arc<Style> {
        &self.document
    }

    /// `document` in its base palette.
    pub(crate) fn from_document(document: Arc<Style>) -> Self {
        Self { document, theme: None }
    }

    /// `document` (this one, edited at runtime) in this style's theme.
    pub(crate) fn edited(&self, document: Arc<Style>) -> Self {
        Self { document, theme: self.theme.clone() }
    }
}

/// Stable numbers for a map's style while it's edited at runtime (`docs/STYLE.md` §13).
///
/// Tiles label their buckets with each layer's **key**, not its position, so adding or removing a layer doesn't
/// relabel what's built; and a map keeps its sources in the order they came, so adding or removing one leaves the
/// others where they are (a removed source keeps its place, empty, until the next style).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Slots {
    /// Each layer's key, in document order.
    pub layers: Vec<u32>,
    /// The key the next layer added gets.
    next_key: u32,
    /// Source ids, in the map's order.
    pub sources: Vec<String>,
}

impl Slots {
    /// Keys for a new style with `layers` layers: their positions.
    pub fn new(layers: usize) -> Self {
        let count = layers as u32;
        Self { layers: (0..count).collect(), next_key: count, sources: Vec::new() }
    }

    /// A layer was added at `index`: its key, which no other layer has had.
    pub fn layer_added(&mut self, index: usize) -> u32 {
        let key = self.next_key;
        self.next_key += 1;
        self.layers.insert(index.min(self.layers.len()), key);
        key
    }

    /// The layer at `index` was removed: its key.
    pub fn layer_removed(&mut self, index: usize) -> Option<u32> {
        (index < self.layers.len()).then(|| self.layers.remove(index))
    }

    /// Where the map keeps source `id`.
    pub fn source(&self, id: &str) -> Option<usize> {
        self.sources.iter().position(|s| s == id)
    }
}

/// Where a source's tiles are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SourceTiles {
    /// A TileJSON document names them (refreshed daily; the cached copy is used offline).
    TileJson(String),
    /// URL templates, used in turn by tile position.
    Templates(Vec<String>),
    /// Cut on workers from the source's GeoJSON (see `gpu_thread::geojson`), which the style document holds.
    GeoJson,
    /// None: the source was removed at runtime, and keeps its place (see [`Slots`]).
    Removed,
}

/// A source, ready for loading.
#[derive(Debug)]
pub(crate) struct CompiledSource {
    /// The id layers use; also names its folder in the tile cache.
    pub id: String,
    pub tiles: SourceTiles,
    /// Overrides of the TileJSON's zoom range.
    pub min_zoom: Option<u8>,
    pub max_zoom: Option<u8>,
    /// The style's attribution, which overrides the TileJSON's.
    pub attribution: Option<String>,
    /// What workers build for this source's tiles.
    pub build: Arc<BuildSpec>,
    /// Some per-feature paint depends on zoom: over-zoomed tiles are rebuilt per zoom level.
    pub samples_zoom: bool,
    /// The tiles bake palette colours in (see [`BuildSpec::bakes_palette`]): theme switches rebuild them.
    pub bakes_palette: bool,
    /// Labels show `localized_name()`: language changes rebuild the tiles.
    pub uses_language: bool,
    /// Labels have text: adding fonts rebuilds the tiles.
    pub uses_fonts: bool,
    /// Symbols show icons: icon changes rebuild the tiles.
    pub uses_icons: bool,
    /// Symbol layers build from it. Tiles shown beyond the source's maximum zoom are laid out again for each zoom level,
    /// so labels keep their spacing on screen.
    pub has_symbols: bool,
}

/// How a style layer is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrawKind {
    Background,
    /// `per_feature`: the mesh format with per-feature paint. `outline`: the outline's `per_feature`, if drawn.
    Fill {
        source: usize,
        per_feature: bool,
        outline: Option<bool>,
    },
    Line {
        source: usize,
        per_feature: bool,
    },
    /// Placed and drawn with every other symbol layer, after all layers.
    Symbol {
        source: usize,
    },
    /// Drawn in layer order, unclipped. `per_feature`: the mesh format with per-feature paint.
    Circle {
        source: usize,
        per_feature: bool,
    },
}

/// A style layer the runtime draws.
#[derive(Clone, Debug)]
pub(crate) struct CompiledLayer {
    /// The layer's index in the document.
    pub index: u32,
    /// Its key: what tile builds label its ranges and labels with (see [`Slots`]).
    pub key: u32,
    pub min_zoom: f64,
    pub max_zoom: f64,
    pub draw: DrawKind,
    /// Some per-feature paint depends on zoom: its blend factors depend on each tile's evaluation zoom.
    pub samples_zoom: bool,
}

/// A style prepared for drawing.
#[derive(Debug)]
pub(crate) struct CompiledStyle {
    pub style: MapStyle,
    /// The palette of the style's theme.
    pub palette: Arc<Palette>,
    /// In the map's order ([`Slots::sources`]).
    pub sources: Vec<CompiledSource>,
    /// Drawn layers, bottom to top.
    pub layers: Vec<CompiledLayer>,
    /// The layers' keys and the sources' places.
    pub slots: Slots,
    /// Layers whose paint was edited and is still blending from the old values to the new.
    pub fades: Vec<PaintFade>,
}

/// Whether a property is built per feature (it reads feature data or feature state).
fn per_feature<T: PropertyType>(property: &Property<T>) -> bool {
    property.class().varies_per_feature()
}

impl CompiledStyle {
    /// Prepares `style`, whose labels build with `symbols` in `language` (`None`: local names).
    pub fn compile(style: &MapStyle, symbols: &Arc<SymbolResources>, language: Option<&str>) -> Self {
        Self::compile_with(style, Slots::new(style.document().layers().len()), symbols, language)
    }

    /// [`compile`](Self::compile) with the layer keys and source places `slots` (a style edited at runtime). Sources
    /// new to `slots` go after the others.
    pub fn compile_with(
        style: &MapStyle,
        mut slots: Slots,
        symbols: &Arc<SymbolResources>,
        language: Option<&str>,
    ) -> Self {
        let document = style.document();
        let palette = Arc::new(document.palette(style.theme()));
        if slots.layers.len() != document.layers().len() {
            debug_assert!(false, "{} layer keys for {} layers", slots.layers.len(), document.layers().len());
            slots = Slots { sources: slots.sources, ..Slots::new(document.layers().len()) };
        }
        for (id, source) in document.sources() {
            match source {
                Source::Vector(_) | Source::GeoJson(_) if slots.source(id).is_none() => slots.sources.push(id.clone()),
                Source::Vector(_) | Source::GeoJson(_) => {}
                other => log::info!("source {id}: {} sources aren't drawn yet", other.type_name()),
            }
        }
        let mut sources: Vec<CompiledSource> = Vec::with_capacity(slots.sources.len());
        for id in &slots.sources {
            let attribution =
                document.source(id).and_then(Source::attribution).filter(|a| !a.trim().is_empty()).map(str::to_string);
            let (tiles, min_zoom, max_zoom) = match document.source(id) {
                Some(Source::Vector(vector)) => {
                    let tiles = match &vector.tiles {
                        StyleTiles::TileJson(url) => SourceTiles::TileJson(url.clone()),
                        StyleTiles::Templates(urls) => SourceTiles::Templates(urls.clone()),
                    };
                    (tiles, vector.minzoom, vector.maxzoom)
                }
                Some(Source::GeoJson(_)) => (SourceTiles::GeoJson, None, None),
                _ => (SourceTiles::Removed, None, None),
            };
            sources.push(CompiledSource {
                id: id.clone(),
                tiles,
                min_zoom,
                max_zoom,
                attribution,
                build: Arc::default(),
                samples_zoom: false,
                bakes_palette: false,
                uses_language: false,
                uses_fonts: false,
                uses_icons: false,
                has_symbols: false,
            });
        }

        let mut builds: Vec<Vec<LayerBuild>> = sources.iter().map(|_| Vec::new()).collect();
        let mut layers = Vec::new();
        for (index, layer) in document.layers().iter().enumerate() {
            if !layer.visible {
                continue;
            }
            let key = slots.layers[index];
            let index = index as u32;
            let source = layer
                .source
                .as_deref()
                .and_then(|s| slots.source(s))
                .filter(|&i| sources[i].tiles != SourceTiles::Removed);
            let mut samples_zoom = false;
            let draw = match (&layer.kind, source) {
                (LayerKind::Background(_), _) => DrawKind::Background,
                (
                    LayerKind::Fill(_) | LayerKind::Line(_) | LayerKind::Symbol(_) | LayerKind::Circle(_),
                    Some(source),
                ) => {
                    let Some(build) = LayerBuild::from_style_layer(key, layer, document.fonts()) else { continue };
                    let draw = match &build.kind {
                        LayerBuildKind::Fill { paint, outline } => DrawKind::Fill {
                            source,
                            per_feature: !paint.is_empty(),
                            outline: outline.as_ref().map(|o| !o.is_empty()),
                        },
                        LayerBuildKind::Line { paint, .. } => DrawKind::Line { source, per_feature: !paint.is_empty() },
                        LayerBuildKind::Symbol(_) => DrawKind::Symbol { source },
                        LayerBuildKind::Circle { paint, .. } => {
                            DrawKind::Circle { source, per_feature: !paint.is_empty() }
                        }
                    };
                    samples_zoom = build.samples_zoom();
                    builds[source].push(build);
                    draw
                }
                (LayerKind::Fill(_) | LayerKind::Line(_) | LayerKind::Symbol(_) | LayerKind::Circle(_), None) => {
                    log::info!("layer {}: its source isn't drawn yet", layer.id);
                    continue;
                }
            };
            layers.push(CompiledLayer {
                index,
                key,
                min_zoom: layer.minzoom,
                max_zoom: layer.maxzoom,
                draw,
                samples_zoom,
            });
        }
        for (source, layers) in sources.iter_mut().zip(builds) {
            let has_symbols = layers.iter().any(|layer| matches!(layer.kind, LayerBuildKind::Symbol(_)));
            let build = BuildSpec {
                layers,
                palette: palette.clone(),
                symbols: has_symbols.then(|| symbols.clone()),
                language: language.map(str::to_owned),
            };
            source.samples_zoom = build.samples_zoom();
            source.bakes_palette = build.bakes_palette();
            source.uses_language = build.uses_language();
            source.uses_icons = build.uses_icons();
            source.has_symbols = has_symbols;
            source.uses_fonts = build.layers.iter().any(
                |layer| matches!(&layer.kind, LayerBuildKind::Symbol(symbol) if symbol.symbol.layout.text.is_some()),
            );
            source.build = Arc::new(build);
        }
        Self { style: style.clone(), palette, sources, layers, slots, fades: Vec::new() }
    }

    /// This style's document shown as `style` (another theme or language, new fonts or icons): the same layer keys,
    /// source places and paint fades.
    pub fn recompile(&self, style: &MapStyle, symbols: &Arc<SymbolResources>, language: Option<&str>) -> Self {
        Self { fades: self.fades.clone(), ..Self::compile_with(style, self.slots.clone(), symbols, language) }
    }

    /// The drawn layer with key `key`.
    pub fn layer(&self, key: u32) -> Option<&CompiledLayer> {
        self.layers.iter().find(|layer| layer.key == key)
    }

    /// The paint fade of the layer with key `key`, if it's fading.
    pub fn fade(&self, key: u32) -> Option<&PaintFade> {
        self.fades.iter().find(|fade| fade.key == key)
    }

    /// Advances the paint fades to `now_ns`, dropping those done. Returns whether any is still going.
    pub fn advance_fades(&mut self, now_ns: u64) -> bool {
        for fade in &mut self.fades {
            fade.advance(now_ns);
        }
        self.fades.retain(|fade| fade.t < 1.0);
        !self.fades.is_empty()
    }

    /// The per-frame values of layer `layer` at `zoom`, with `palette`. `eval_zoom` is the evaluation zoom of the
    /// layer's tiles in view (for the blend factors of per-feature paint). A layer whose paint was just edited blends
    /// from its old values ([`PaintFade`]).
    pub fn uniforms(&self, layer: &CompiledLayer, zoom: f64, eval_zoom: f64, palette: &Palette) -> LayerUniforms {
        let Some(style_layer) = self.style.document().layers().get(layer.index as usize) else {
            return LayerUniforms::Background([0.0; 4]);
        };
        let now = layer_uniforms(style_layer, zoom, eval_zoom, palette);
        match self.fade(layer.key) {
            Some(fade) => {
                let uniforms = |layer: &Layer| layer_uniforms(layer, zoom, eval_zoom, palette);
                let from = fade.from.blend(&uniforms, &LayerUniforms::lerp);
                from.lerp(&now, fade.t)
            }
            None => now,
        }
    }
}

/// A layer's paint edited at runtime: its per-frame values blend from the old ones to the new over the layer's
/// transition, eased as theme switches are (`docs/STYLE.md` §11).
#[derive(Clone, Debug)]
pub(crate) struct PaintFade {
    /// The layer's key.
    pub key: u32,
    /// What it looked like when the edit came.
    pub from: FadeFrom,
    /// Set by the first frame, so the fade starts when it's first shown.
    start_ns: Option<u64>,
    duration_ns: u64,
    /// The eased progress, 0–1, as of the last frame.
    pub t: f32,
}

impl PaintFade {
    /// A fade of layer `key` from `from`, over `duration_ms`. `None` for a duration of 0: the new values apply at once.
    pub fn new(key: u32, from: FadeFrom, duration_ms: u32) -> Option<Self> {
        (duration_ms > 0).then(|| Self {
            key,
            from,
            start_ns: None,
            duration_ns: u64::from(duration_ms) * 1_000_000,
            t: 0.0,
        })
    }

    fn advance(&mut self, now_ns: u64) {
        let start = *self.start_ns.get_or_insert(now_ns);
        let t = (now_ns.saturating_sub(start) as f64 / self.duration_ns as f64).min(1.0);
        self.t = Easing::CubicBezier(CubicBezier::new(0.42, 0.0, 0.58, 1.0)).ease(t) as f32;
    }

    /// Where the fade is now, frozen, for a newer edit of the same layer to fade from: this fade's start blended
    /// towards `to` (the layer as this fade ends).
    pub fn frozen(&self, to: Arc<Layer>) -> FadeFrom {
        // Deeper than this, the oldest step is skipped: edits that come faster than frames needn't be seen one by one.
        const MAX_DEPTH: usize = 4;
        if self.from.depth() >= MAX_DEPTH {
            return FadeFrom::Layer(to);
        }
        FadeFrom::Blend { from: Box::new(self.from.clone()), to, t: self.t }
    }
}

/// Where a paint fade starts: the layer as it was, or a fade stopped part way by a newer edit.
#[derive(Clone, Debug)]
pub(crate) enum FadeFrom {
    Layer(Arc<Layer>),
    /// `from` blended towards `to` by `t`.
    Blend {
        from: Box<FadeFrom>,
        to: Arc<Layer>,
        t: f32,
    },
}

impl FadeFrom {
    /// The values of the start: `value` of a layer, and `lerp` between two values.
    pub fn blend<T>(&self, value: &impl Fn(&Layer) -> T, lerp: &impl Fn(&T, &T, f32) -> T) -> T {
        match self {
            FadeFrom::Layer(layer) => value(layer),
            FadeFrom::Blend { from, to, t } => lerp(&from.blend(value, lerp), &value(to), *t),
        }
    }

    fn depth(&self) -> usize {
        match self {
            FadeFrom::Layer(_) => 1,
            FadeFrom::Blend { from, .. } => from.depth() + 1,
        }
    }
}

/// The per-frame values of `style_layer` at `zoom`, with `palette` (see [`CompiledStyle::uniforms`]).
fn layer_uniforms(style_layer: &Layer, zoom: f64, eval_zoom: f64, palette: &Palette) -> LayerUniforms {
    Eval { cx: EvalContext::new(palette).with_zoom(zoom), zoom, eval_zoom }.uniforms(style_layer)
}

impl Eval<'_> {
    /// The per-frame values of `style_layer`.
    fn uniforms(&self, style_layer: &Layer) -> LayerUniforms {
        let eval = self;
        match &style_layer.kind {
            LayerKind::Background(background) => {
                let color = eval.value(&background.paint.color);
                let opacity = eval.value(&background.paint.opacity);
                LayerUniforms::Background(straight(color, opacity))
            }
            LayerKind::Fill(fill) => {
                let paint = &fill.paint;
                let fill_uniforms = FillPaint {
                    color: eval.color(&paint.color),
                    opacity: eval.number(&paint.opacity) as f32,
                    t: eval.t(&paint.color).max(eval.t(&paint.opacity)),
                };
                let outline = paint.outline_color.as_ref().map(|color| LinePaint {
                    color: eval.color(color),
                    opacity: eval.number(&paint.opacity) as f32,
                    width: eval.number(&paint.outline_width) as f32,
                    offset: 0.0,
                    blur: 0.0,
                    t: [eval.t(color).max(eval.t(&paint.opacity)), eval.t(&paint.outline_width), 0.0, 0.0],
                    dash: None,
                });
                LayerUniforms::Fill { fill: fill_uniforms, outline }
            }
            LayerKind::Line(line) => {
                let paint = &line.paint;
                let dash = paint.dasharray.as_ref().map(|dasharray| {
                    let values = eval.value(dasharray);
                    let mut lengths = [0.0f32; 8];
                    for (slot, value) in lengths.iter_mut().zip(&values) {
                        *slot = value.max(0.0) as f32;
                    }
                    let dash = Dash::new(&lengths[..values.len().min(8)]);
                    // Round caps round every dash (`[0, 2]` is dotted), as in MapLibre.
                    if line.layout.cap == LineCap::Round { dash.rounded() } else { dash }
                });
                LayerUniforms::Line(LinePaint {
                    color: eval.color(&paint.color),
                    opacity: eval.number(&paint.opacity) as f32,
                    width: eval.number_or(&paint.width, 1.0) as f32,
                    offset: eval.number_or(&paint.offset, 0.0) as f32,
                    blur: eval.number_or(&paint.blur, 0.0) as f32,
                    t: [
                        eval.t(&paint.color).max(eval.t(&paint.opacity)),
                        eval.t(&paint.width),
                        eval.t(&paint.offset),
                        eval.t(&paint.blur),
                    ],
                    dash: dash.filter(|d| d.count > 0 && d.lengths.iter().any(|&l| l > 0.0)),
                })
            }
            LayerKind::Circle(circle) => {
                let paint = &circle.paint;
                let shadow = paint.shadow.as_ref().map(|shadow| CircleShadow {
                    color: eval.color(&shadow.color),
                    blur: eval.number_or(&shadow.blur, 0.0) as f32,
                    offset: if per_feature(&shadow.offset) {
                        [0.0; 2]
                    } else {
                        eval.value(&shadow.offset).map(|v| v as f32)
                    },
                });
                let [shadow_color, shadow_blur, shadow_offset] = paint
                    .shadow
                    .as_ref()
                    .map_or([0.0; 3], |shadow| [eval.t(&shadow.color), eval.t(&shadow.blur), eval.t(&shadow.offset)]);
                LayerUniforms::Circle(CirclePaint {
                    radius: eval.number(&paint.radius) as f32,
                    color: eval.color(&paint.color),
                    opacity: eval.number(&paint.opacity) as f32,
                    stroke_width: eval.number(&paint.stroke_width) as f32,
                    stroke_color: eval.color(&paint.stroke_color),
                    stroke_opacity: eval.number(&paint.stroke_opacity) as f32,
                    blur: eval.number_or(&paint.blur, 0.0) as f32,
                    shadow,
                    t: [
                        eval.t(&paint.color).max(eval.t(&paint.opacity)),
                        eval.t(&paint.radius),
                        eval.t(&paint.stroke_width),
                        eval.t(&paint.blur),
                        eval.t(&paint.stroke_color).max(eval.t(&paint.stroke_opacity)),
                        shadow_color,
                        shadow_blur,
                        shadow_offset,
                    ],
                })
            }
            LayerKind::Symbol(_) => LayerUniforms::Background([0.0; 4]),
        }
    }
}

/// Per-frame evaluation of one layer's properties.
struct Eval<'a> {
    cx: EvalContext<'a>,
    zoom: f64,
    eval_zoom: f64,
}

impl Eval<'_> {
    fn value<T: PropertyType>(&self, property: &Property<T>) -> T {
        property.eval(&self.cx)
    }

    /// A per-frame colour, or white when it's built per feature (the vertices carry it).
    fn color(&self, property: &Property<Color>) -> [f32; 4] {
        if per_feature(property) { [1.0; 4] } else { property.eval(&self.cx).to_array() }
    }

    /// A per-frame number, or 1 when it's built per feature (multiplied with the vertex value).
    fn number(&self, property: &Property<f64>) -> f64 {
        self.number_or(property, 1.0)
    }

    /// A per-frame number, or `neutral` when it's built per feature.
    fn number_or(&self, property: &Property<f64>, neutral: f64) -> f64 {
        if per_feature(property) { neutral } else { property.eval(&self.cx) }
    }

    /// The blend factor between a per-feature property's two zoom samples.
    fn t<T: PropertyType>(&self, property: &Property<T>) -> f32 {
        let class = property.class();
        if class.varies_per_feature() && class.depends_on_zoom() {
            property.zoom_stops(self.eval_zoom, self.eval_zoom + 1.0).factor(self.zoom)
        } else {
            0.0
        }
    }
}

/// Colour with opacity folded into alpha (straight alpha).
fn straight(color: Color, opacity: f64) -> [f32; 4] {
    let [r, g, b, a] = color.to_array();
    [r, g, b, a * opacity.clamp(0.0, 1.0) as f32]
}

/// A layer's per-frame values. Paint of per-feature meshes combines with them (see `level_geometry::vertex`): a
/// property built per feature leaves its uniform neutral, and `t` blends the vertices' two zoom samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum LayerUniforms {
    /// Straight-alpha colour with the opacity folded in.
    Background([f32; 4]),
    Fill {
        fill: FillPaint,
        outline: Option<LinePaint>,
    },
    Line(LinePaint),
    Circle(CirclePaint),
}

impl LayerUniforms {
    /// Part way from these values to `to` (`t` 0–1): numbers blend linearly, colours in sRGB, dash patterns length by
    /// length; what can't blend switches half way. Blend factors are `to`'s.
    pub fn lerp(&self, to: &LayerUniforms, t: f32) -> LayerUniforms {
        match (self, to) {
            (LayerUniforms::Background(a), LayerUniforms::Background(b)) => LayerUniforms::Background(mix4(a, b, t)),
            (LayerUniforms::Fill { fill: a, outline: ao }, LayerUniforms::Fill { fill: b, outline: bo }) => {
                LayerUniforms::Fill {
                    fill: FillPaint { color: mix4(&a.color, &b.color, t), opacity: mix(a.opacity, b.opacity, t), ..*b },
                    outline: match (ao, bo) {
                        (Some(a), Some(b)) => Some(lerp_line(a, b, t)),
                        _ => *bo,
                    },
                }
            }
            (LayerUniforms::Line(a), LayerUniforms::Line(b)) => LayerUniforms::Line(lerp_line(a, b, t)),
            (LayerUniforms::Circle(a), LayerUniforms::Circle(b)) => {
                // A shadow coming or going fades in or out.
                let shadow = match (a.shadow, b.shadow) {
                    (Some(sa), Some(sb)) => Some(CircleShadow {
                        color: mix4(&sa.color, &sb.color, t),
                        blur: mix(sa.blur, sb.blur, t),
                        offset: [mix(sa.offset[0], sb.offset[0], t), mix(sa.offset[1], sb.offset[1], t)],
                    }),
                    (None, Some(sb)) => Some(CircleShadow { color: faded(sb.color, t), ..sb }),
                    (Some(sa), None) => Some(CircleShadow { color: faded(sa.color, 1.0 - t), ..sa }),
                    (None, None) => None,
                };
                LayerUniforms::Circle(CirclePaint {
                    radius: mix(a.radius, b.radius, t),
                    color: mix4(&a.color, &b.color, t),
                    opacity: mix(a.opacity, b.opacity, t),
                    stroke_width: mix(a.stroke_width, b.stroke_width, t),
                    stroke_color: mix4(&a.stroke_color, &b.stroke_color, t),
                    stroke_opacity: mix(a.stroke_opacity, b.stroke_opacity, t),
                    blur: mix(a.blur, b.blur, t),
                    shadow,
                    ..*b
                })
            }
            _ => *to,
        }
    }
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn mix4(a: &[f32; 4], b: &[f32; 4], t: f32) -> [f32; 4] {
    std::array::from_fn(|i| mix(a[i], b[i], t))
}

/// `color` with its alpha scaled by `t`.
fn faded(color: [f32; 4], t: f32) -> [f32; 4] {
    [color[0], color[1], color[2], color[3] * t]
}

fn lerp_line(a: &LinePaint, b: &LinePaint, t: f32) -> LinePaint {
    let dash = match (a.dash, b.dash) {
        (Some(da), Some(db)) if da.count == db.count && da.round == db.round => {
            Some(Dash { lengths: std::array::from_fn(|i| mix(da.lengths[i], db.lengths[i], t)), ..db })
        }
        _ if t < 0.5 => a.dash,
        _ => b.dash,
    };
    LinePaint {
        color: mix4(&a.color, &b.color, t),
        opacity: mix(a.opacity, b.opacity, t),
        width: mix(a.width, b.width, t),
        offset: mix(a.offset, b.offset, t),
        blur: mix(a.blur, b.blur, t),
        t: b.t,
        dash,
    }
}

#[cfg(test)]
mod tests {
    use level_geometry::{LineCap as GeoCap, LineJoin as GeoJoin};

    use super::*;

    const STYLE: &str = r##"{
      "version": 1,
      "sources": {
        "base": { "type": "vector", "tiles": ["https://t/{z}/{x}/{y}.pbf"], "maxzoom": 14 },
        "points": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } }
      },
      "colors": { "land": "#f3f3f3", "water": "#cdd1d6", "road": "#ffffff" },
      "themes": { "dark": { "land": "#111111", "water": "#1a1d21", "road": "#262626" } },
      "layers": [
        { "id": "land", "type": "background", "color": "@land", "opacity": "interpolate(linear, zoom, 0 => 0.5, 10 => 1)" },
        { "id": "water", "type": "fill", "source": "base", "source_layer": "water", "color": "@water",
          "outline_color": "#000000", "outline_width": "interpolate(linear, zoom, 10 => 1, 20 => 3)" },
        { "id": "landuse", "type": "fill", "source": "base", "source_layer": "landuse",
          "color": "class == 'park' ? #00ff00 : @land" },
        { "id": "roads", "type": "line", "source": "base", "source_layer": "transportation", "color": "@road",
          "width": "interpolate(linear, zoom, 12 => class == 'primary' ? 2 : 1, 16 => class == 'primary' ? 8 : 4)",
          "dasharray": [2, 1], "join": "round", "cap": "round" },
        { "id": "hidden", "type": "line", "source": "base", "source_layer": "x", "visible": false },
        { "id": "pins", "type": "circle", "source": "points" },
        { "id": "dots", "type": "circle", "source": "base", "source_layer": "poi",
          "radius": "interpolate(linear, zoom, 10 => 2, 20 => 12)", "color": "class == 'cafe' ? @water : #ff0000",
          "opacity": 0.5, "stroke_width": "rank > 10 ? 2 : 1", "stroke_color": "@road", "blur": 0.25,
          "shadow": { "blur": 2, "offset": [1, 2] }, "sort_key": "rank" }
      ]
    }"##;

    fn resources() -> Arc<SymbolResources> {
        Arc::new(SymbolResources::new(Arc::new(level_text::FontLibrary::with_builtin_fonts())))
    }

    fn compile(style: &MapStyle) -> CompiledStyle {
        CompiledStyle::compile(style, &resources(), None)
    }

    fn compiled() -> CompiledStyle {
        compile(&MapStyle::from_jsonc(STYLE).unwrap())
    }

    #[test]
    fn splits_paint_by_evaluation_class() {
        let c = compiled();
        assert_eq!(c.sources.len(), 2);
        assert_eq!(c.sources[0].tiles, SourceTiles::Templates(vec!["https://t/{z}/{x}/{y}.pbf".into()]));
        assert_eq!((c.sources[1].id.as_str(), &c.sources[1].tiles), ("points", &SourceTiles::GeoJson));
        assert_eq!(c.sources[1].build.layers.len(), 1, "the GeoJSON source builds its circle layer");
        assert!(c.sources[0].samples_zoom, "road widths depend on zoom and class");
        assert!(!c.sources[0].bakes_palette, "landuse picks @land per feature: kept as a token");
        let draws: Vec<DrawKind> = c.layers.iter().map(|l| l.draw).collect();
        assert_eq!(
            draws,
            [
                DrawKind::Background,
                DrawKind::Fill { source: 0, per_feature: false, outline: Some(false) },
                DrawKind::Fill { source: 0, per_feature: true, outline: None },
                DrawKind::Line { source: 0, per_feature: true },
                DrawKind::Circle { source: 1, per_feature: false },
                DrawKind::Circle { source: 0, per_feature: true },
            ],
            "hidden layers are skipped"
        );
        let build = &c.sources[0].build;
        assert_eq!(build.layers.len(), 4);
        let LayerBuildKind::Circle { paint, sort_key } = &build.layers[3].kind else { panic!() };
        assert!(paint.color.is_some() && paint.stroke_width.is_some() && sort_key.is_some());
        assert!(paint.radius.is_none() && paint.shadow_offset.is_none(), "only zoom: per frame");
        let LayerBuildKind::Line { style, paint } = &build.layers[2].kind else { panic!() };
        assert_eq!((style.join, style.cap), (GeoJoin::Round, GeoCap::Round));
        assert!(paint.width.is_some() && paint.color.is_none(), "only the width is per feature");
    }

    #[test]
    fn per_frame_values() {
        let c = compiled();
        let palette = c.palette.clone();
        let at = |i: usize, zoom: f64| c.uniforms(&c.layers[i], zoom, zoom.floor(), &palette);

        let LayerUniforms::Background(land) = at(0, 5.0) else { panic!() };
        assert!((land[3] - 0.75).abs() < 1e-6 && (land[0] - 243.0 / 255.0).abs() < 1e-6);

        let LayerUniforms::Fill { fill, outline: Some(outline) } = at(1, 15.0) else { panic!() };
        assert_eq!(fill.color, Color::from_rgba8(0xcd, 0xd1, 0xd6, 255).to_array());
        assert!((outline.width - 2.0).abs() < 1e-6);

        // Per-feature colour: white uniform, the vertices carry it.
        let LayerUniforms::Fill { fill, .. } = at(2, 15.0) else { panic!() };
        assert_eq!((fill.color, fill.t), ([1.0; 4], 0.0));

        // Per-feature width with zoom: uniform width 1; the vertices hold the curve's stops around [14, 15] (12 and
        // 16), blended at (14.25 − 12) / 4.
        let LayerUniforms::Line(road) = at(3, 14.25) else { panic!() };
        assert_eq!(road.width, 1.0);
        assert!((road.t[1] - 0.5625).abs() < 1e-6, "{:?}", road.t);
        assert_eq!(road.dash.map(|d| (d.count, d.lengths[0], d.lengths[1])), Some((2, 2.0, 1.0)));
        assert_eq!(road.color, [1.0; 4]);

        // Circles: the radius follows zoom; the colour and stroke width are per feature (neutral here); the rest,
        // the shadow included, per frame.
        let LayerUniforms::Circle(dots) = at(5, 15.0) else { panic!() };
        assert!((dots.radius - 7.0).abs() < 1e-6);
        assert_eq!((dots.color, dots.opacity, dots.stroke_width, dots.blur), ([1.0; 4], 0.5, 1.0, 0.25));
        assert_eq!(dots.stroke_color, [1.0; 4], "@road is white");
        let shadow = dots.shadow.expect("a shadow");
        assert_eq!(shadow.color, Color::from_rgba8(0, 0, 0, 0x40).to_array(), "the default colour");
        assert_eq!((shadow.blur, shadow.offset), (2.0, [1.0, 2.0]));
        assert_eq!(dots.t, [0.0; 8], "nothing per feature depends on zoom");
    }

    #[test]
    fn themes_swap_the_palette() {
        let dark = compile(&MapStyle::from_jsonc(STYLE).unwrap().with_theme(Some("dark")));
        let LayerUniforms::Background(land) = dark.uniforms(&dark.layers[0], 12.0, 12.0, &dark.palette) else {
            panic!()
        };
        assert_eq!(land, Color::from_rgba8(0x11, 0x11, 0x11, 255).to_array());
        // Mid-switch: half way between the palettes.
        let light = compiled();
        let mid = Palette::lerp(&light.palette, &dark.palette, 0.5);
        let LayerUniforms::Background(land) = light.uniforms(&light.layers[0], 12.0, 12.0, &mid) else { panic!() };
        let expected = Color::from_rgba8(0xf3, 0xf3, 0xf3, 255).lerp(Color::from_rgba8(0x11, 0x11, 0x11, 255), 0.5);
        assert_eq!(land, expected.to_array());
    }

    #[test]
    fn built_in_styles_parse() {
        let light = MapStyle::light();
        assert!(light.warnings().is_empty(), "{:?}", light.warnings());
        let compiled = compile(&light);
        assert!(!compiled.sources.is_empty() && compiled.layers.len() > 20);
        assert!(compiled.sources.iter().all(|s| !s.bakes_palette), "Level Light's theme switches never rebuild tiles");
        // Its labels: drawn as symbol layers, built with the fonts, following the map language.
        let labels = compiled.layers.iter().filter(|l| matches!(l.draw, DrawKind::Symbol { .. })).count();
        assert_eq!(labels, 7);
        let base = &compiled.sources[0];
        assert!(base.uses_fonts && base.uses_language && !base.uses_icons);
        assert!(base.build.symbols.is_some());
        let german = CompiledStyle::compile(&light, &resources(), Some("de"));
        assert_eq!(german.sources[0].build.language.as_deref(), Some("de"));
        assert_eq!(MapStyle::dark().theme(), Some("dark"));
        assert!(light.document().themes().contains_key("dark"));
    }

    #[test]
    fn runtime_edits_keep_layer_keys_and_source_places() {
        let style = MapStyle::from_jsonc(STYLE).unwrap();
        let before = compile(&style);
        let mut document = style.document().clone();
        let mut slots = before.slots.clone();
        let empty = r#"{ "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } }"#;
        document.add_source_json("extra", empty).unwrap();
        document.add_layer_json(r#"{ "id": "extra", "type": "circle", "source": "extra" }"#, Some("water")).unwrap();
        assert_eq!(slots.layer_added(1), 7, "a key no layer has had");
        document.remove_layer("pins").unwrap();
        assert_eq!(slots.layer_removed(6), Some(5));
        document.remove_source("points").unwrap();
        let after = CompiledStyle::compile_with(&style.edited(Arc::new(document)), slots, &resources(), None);

        // A source removed keeps its place, empty; one added goes after the others.
        let sources: Vec<(&str, &SourceTiles)> = after.sources.iter().map(|s| (s.id.as_str(), &s.tiles)).collect();
        assert_eq!(sources[1..], [("points", &SourceTiles::Removed), ("extra", &SourceTiles::GeoJson)]);
        assert!(after.sources[1].build.is_empty());
        // Layers keep their keys wherever they move; new ones get new keys, and builds use them.
        let keys: Vec<(u32, u32)> = after.layers.iter().map(|l| (l.index, l.key)).collect();
        assert_eq!(keys, [(0, 0), (1, 7), (2, 1), (3, 2), (4, 3), (6, 6)], "(position, key), the hidden layer skipped");
        assert_eq!(after.layer(7).map(|l| l.draw), Some(DrawKind::Circle { source: 2, per_feature: false }));
        let built: Vec<u32> = after.sources[0].build.layers.iter().map(|l| l.layer).collect();
        assert_eq!(built, [1, 2, 3, 6]);
        assert_eq!(after.sources[2].build.layers.iter().map(|l| l.layer).collect::<Vec<_>>(), [7]);
    }

    #[test]
    fn paint_edits_blend_from_the_old_values() {
        let style = MapStyle::from_jsonc(STYLE).unwrap();
        let before = compile(&style);
        let edit = |from: &CompiledStyle, color: &str| {
            let mut document = from.style.document().clone();
            document.set_layer_property("water", "color", serde_json::json!(color)).unwrap();
            let mut edited = CompiledStyle::compile_with(
                &from.style.edited(Arc::new(document)),
                from.slots.clone(),
                &resources(),
                None,
            );
            let old = Arc::new(from.style.document().layers()[1].clone());
            let start = from.fade(1).map_or(FadeFrom::Layer(old.clone()), |fade| fade.frozen(old));
            edited.fades.extend(PaintFade::new(1, start, 1000));
            edited
        };
        let color = |c: &CompiledStyle| {
            let LayerUniforms::Fill { fill, .. } = c.uniforms(c.layer(1).unwrap(), 15.0, 15.0, &c.palette) else {
                panic!()
            };
            fill.color
        };
        let close = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3);
        let water = Color::from_rgba8(0xcd, 0xd1, 0xd6, 255).to_array();

        let mut black = edit(&before, "#000000");
        assert_eq!(color(&black), water, "until its first frame, the old colour");
        assert!(black.advance_fades(1_000));
        assert_eq!(color(&black), water);
        // Half way through (eased symmetrically): half way between the colours.
        assert!(black.advance_fades(500_001_000));
        let mid = color(&black);
        assert!(close(mid, [water[0] / 2.0, water[1] / 2.0, water[2] / 2.0, 1.0]), "{mid:?}");

        // Another edit then starts from there, without a jump.
        let mut white = edit(&black, "#ffffff");
        assert!(close(color(&white), mid));
        assert!(white.advance_fades(0) && white.advance_fades(250_000_000));
        let [r, ..] = color(&white);
        assert!(r > mid[0] && r < 1.0, "{r}");
        // And it ends on the new colour; the fade is gone.
        assert!(!white.advance_fades(1_000_000_000));
        assert_eq!(color(&white), [1.0; 4]);
        assert!(white.fade(1).is_none());
    }
}
