//! The loaded style: sources, fonts, palettes and layers.

use std::collections::{BTreeMap, BTreeSet};

use crate::diag::Diagnostic;
use crate::layers::{LayerKind, LayerType};
use crate::{EvalContext, Expression, Palette, Property};

/// A loaded, validated style. See `docs/STYLE.md` for the format.
///
/// Load one with [`Style::from_jsonc`]; edit it at runtime with [`Style::add_layer_json`],
/// [`Style::set_layer_property`] and friends, which keep it valid.
///
/// ```
/// use level_style::Style;
/// let style = Style::from_jsonc(r##"{
///   "version": 1,
///   "colors": { "land": "#f3f3f1" },
///   "themes": { "dark": { "land": "#111111" } },
///   "layers": [{ "id": "land", "type": "background", "color": "@land" }]
/// }"##)?;
/// assert_eq!(style.layers()[0].id, "land");
/// assert_eq!(style.palette(Some("dark")).get("land").unwrap().to_string(), "#111111");
/// # Ok::<(), level_style::StyleError>(())
/// ```
#[derive(Clone, Debug)]
pub struct Style {
    pub(crate) version: u32,
    pub(crate) name: Option<String>,
    pub(crate) metadata: serde_json::Value,
    pub(crate) sources: BTreeMap<String, Source>,
    pub(crate) fonts: BTreeMap<String, Vec<String>>,
    pub(crate) colors: Palette,
    pub(crate) themes: BTreeMap<String, Palette>,
    pub(crate) transition_ms: u32,
    pub(crate) layers: Vec<Layer>,
    pub(crate) warnings: Vec<Diagnostic>,
}

impl Style {
    /// The format version (always 1).
    pub fn version(&self) -> u32 {
        self.version
    }

    /// The style's name.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// The free-form `metadata`, or `null`.
    pub fn metadata(&self) -> &serde_json::Value {
        &self.metadata
    }

    /// The sources, by id.
    pub fn sources(&self) -> &BTreeMap<String, Source> {
        &self.sources
    }

    /// The source with this id.
    pub fn source(&self, id: &str) -> Option<&Source> {
        self.sources.get(id)
    }

    /// The font stacks, by name.
    pub fn fonts(&self) -> &BTreeMap<String, Vec<String>> {
        &self.fonts
    }

    /// The font stack for a symbol layer's `font`: the named stack, or for `None` the stack called `default`.
    /// `None` means the engine's built-in font.
    pub fn font_stack(&self, font: Option<&str>) -> Option<&[String]> {
        self.fonts.get(font.unwrap_or("default")).map(Vec::as_slice)
    }

    /// The base palette (`colors`), resolved.
    pub fn colors(&self) -> &Palette {
        &self.colors
    }

    /// The themes' complete palettes, by theme name.
    pub fn themes(&self) -> &BTreeMap<String, Palette> {
        &self.themes
    }

    /// The complete palette of a theme, or the base palette for `None` (or a theme the style doesn't define).
    pub fn palette(&self, theme: Option<&str>) -> Palette {
        theme.and_then(|name| self.themes.get(name)).unwrap_or(&self.colors).clone()
    }

    /// The default paint transition, in milliseconds.
    pub fn transition_ms(&self) -> u32 {
        self.transition_ms
    }

    /// The transition for a layer: its own, or the style's default.
    pub fn layer_transition_ms(&self, layer: &Layer) -> u32 {
        layer.transition_ms.unwrap_or(self.transition_ms)
    }

    /// The layers, bottom first.
    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }

    /// The layer with this id.
    pub fn layer(&self, id: &str) -> Option<&Layer> {
        self.layers.iter().find(|l| l.id == id)
    }

    /// The index of the layer with this id.
    pub fn layer_index(&self, id: &str) -> Option<usize> {
        self.layers.iter().position(|l| l.id == id)
    }

    /// The layers that draw a source.
    pub fn layers_using_source<'a>(&'a self, source: &'a str) -> impl Iterator<Item = &'a Layer> + 'a {
        self.layers.iter().filter(move |l| l.source.as_deref() == Some(source))
    }

    /// Warnings from loading and from runtime edits (unknown keys, deprecated spellings…).
    pub fn warnings(&self) -> &[Diagnostic] {
        &self.warnings
    }

    /// Forgets the warnings.
    pub fn clear_warnings(&mut self) {
        self.warnings.clear();
    }
}

/// One layer of a style.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Layer {
    /// The unique id.
    pub id: String,
    /// The source id (`None` for background layers).
    pub source: Option<String>,
    /// The tile layer to read, for vector sources.
    pub source_layer: Option<String>,
    /// Which features to draw; `None` draws all of them.
    pub filter: Option<Expression>,
    /// The layer is drawn when `minzoom <= zoom < maxzoom`.
    pub minzoom: f64,
    /// See `minzoom`.
    pub maxzoom: f64,
    /// Hidden layers aren't drawn, and their tiles aren't built.
    pub visible: bool,
    /// The paint transition in ms; `None` uses the style's.
    pub transition_ms: Option<u32>,
    /// Whether the layer's features are included in click hit tests.
    pub interactive: bool,
    /// Accessibility information for the layer's features.
    pub accessibility: Option<Accessibility>,
    /// The type and its typed properties.
    pub kind: LayerKind,
}

/// The `accessibility` object of a layer.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Accessibility {
    /// The label reported for each visible feature.
    pub label: Property<String>,
}

/// The feature properties a layer reads, so a tile decoder can skip the rest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FeatureKeys {
    /// Property keys read by name.
    pub keys: BTreeSet<String>,
    /// Whether `localized_name()` is used, which also reads `name:<map language>` (and its primary subtag).
    pub localized_names: bool,
}

impl Layer {
    pub(crate) fn new(id: String, layer_type: LayerType) -> Layer {
        Layer {
            id,
            source: None,
            source_layer: None,
            filter: None,
            minzoom: 0.0,
            maxzoom: 24.0,
            visible: true,
            transition_ms: None,
            interactive: false,
            accessibility: None,
            kind: layer_type.default_kind(),
        }
    }

    /// The layer type.
    pub fn layer_type(&self) -> LayerType {
        self.kind.layer_type()
    }

    /// Whether the layer is drawn at `zoom`: visible, and `minzoom <= zoom < maxzoom`.
    pub fn is_visible_at(&self, zoom: f64) -> bool {
        self.visible && self.minzoom <= zoom && zoom < self.maxzoom
    }

    /// Whether a feature passes the filter. A filter that fails at runtime excludes the feature.
    pub fn matches(&self, cx: &EvalContext<'_>) -> bool {
        self.filter.as_ref().is_none_or(|filter| filter.eval_bool(cx).unwrap_or(false))
    }

    /// The sort key, for symbol and circle layers.
    pub fn sort_key(&self) -> Option<&Property<f64>> {
        self.kind.sort_key()
    }

    /// Calls `f` with every expression of the layer: filter, accessibility label and properties.
    pub fn for_each_expression(&self, mut f: impl FnMut(&Expression)) {
        if let Some(filter) = &self.filter {
            f(filter);
        }
        if let Some(label) = self.accessibility.as_ref().and_then(|a| a.label.expression()) {
            f(label);
        }
        self.kind.for_each_expression(&mut f);
    }

    /// The feature properties the layer reads.
    pub fn feature_keys(&self) -> FeatureKeys {
        let mut out = FeatureKeys::default();
        self.for_each_expression(|expression| {
            expression.for_each_property_key(|key| {
                if !out.keys.contains(key) {
                    out.keys.insert(key.to_string());
                }
            });
            out.localized_names |= expression.uses_language();
        });
        out
    }

    /// Whether any of the layer's values depend on the map language (so a language change rebuilds its tiles).
    pub fn uses_language(&self) -> bool {
        let mut uses = false;
        self.for_each_expression(|e| uses |= e.uses_language());
        uses
    }
}

/// A data source.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Source {
    /// Mapbox Vector Tiles.
    Vector(VectorSource),
    /// GeoJSON, tiled on the device.
    GeoJson(GeoJsonSource),
}

impl Source {
    /// `vector` or `geojson`.
    pub fn type_name(&self) -> &'static str {
        match self {
            Source::Vector(_) => "vector",
            Source::GeoJson(_) => "geojson",
        }
    }

    /// The attribution set in the style.
    pub fn attribution(&self) -> Option<&str> {
        match self {
            Source::Vector(v) => v.attribution.as_deref(),
            Source::GeoJson(g) => g.attribution.as_deref(),
        }
    }
}

/// A vector tile source.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct VectorSource {
    /// Where the tiles come from.
    pub tiles: TileSource,
    /// The lowest zoom with tiles; `None` takes TileJSON's, or 0 for URL templates.
    pub minzoom: Option<u8>,
    /// The highest zoom with tiles; `None` takes TileJSON's, or 14 for URL templates.
    pub maxzoom: Option<u8>,
    /// `[west, south, east, north]` in degrees.
    pub bounds: Option<[f64; 4]>,
    /// Attribution text.
    pub attribution: Option<String>,
}

impl VectorSource {
    /// The lowest zoom with tiles, when no TileJSON says otherwise.
    pub fn minzoom_or_default(&self) -> u8 {
        self.minzoom.unwrap_or(0)
    }

    /// The highest zoom with tiles, when no TileJSON says otherwise.
    pub fn maxzoom_or_default(&self) -> u8 {
        self.maxzoom.unwrap_or(14)
    }
}

/// Where vector tiles come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TileSource {
    /// The URL of a TileJSON document.
    TileJson(String),
    /// Tile URL templates with `{z}`, `{x}` and `{y}`.
    Templates(Vec<String>),
}

/// A GeoJSON source.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct GeoJsonSource {
    /// The data.
    pub data: GeoJsonData,
    /// Whether points are clustered.
    pub cluster: bool,
    /// The cluster radius in dp.
    pub cluster_radius: f64,
    /// The highest zoom that clusters points.
    pub cluster_max_zoom: u8,
    /// Aggregated cluster properties, by name.
    pub cluster_properties: BTreeMap<String, ClusterProperty>,
    /// A property to use as the feature id.
    pub promote_id: Option<String>,
    /// The highest zoom the data is tiled at.
    pub max_zoom: u8,
    /// Simplification tolerance in dp.
    pub tolerance: f64,
    /// Tile buffer in dp.
    pub buffer: u32,
    /// Attribution text.
    pub attribution: Option<String>,
}

/// GeoJSON data: a URL or an inline object.
#[derive(Clone, Debug, PartialEq)]
pub enum GeoJsonData {
    /// A URL to fetch.
    Url(String),
    /// Inline GeoJSON (a `FeatureCollection`, `Feature` or geometry).
    Inline(serde_json::Value),
}

/// An aggregated cluster property.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ClusterProperty {
    /// How values are combined.
    pub op: ClusterOp,
    /// The value per point: a Number for `sum`, `min` and `max`, a Bool for `any` and `all`.
    pub value: Expression,
}

/// How a cluster property combines the values of its points.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClusterOp {
    /// The sum of the values.
    Sum,
    /// The smallest value.
    Min,
    /// The largest value.
    Max,
    /// `true` if any value is `true`.
    Any,
    /// `true` if every value is `true`.
    All,
}

impl ClusterOp {
    /// Every op name.
    pub const NAMES: [&'static str; 5] = ["sum", "min", "max", "any", "all"];

    /// The op with this name.
    pub fn from_name(name: &str) -> Option<ClusterOp> {
        Some(match name {
            "sum" => ClusterOp::Sum,
            "min" => ClusterOp::Min,
            "max" => ClusterOp::Max,
            "any" => ClusterOp::Any,
            "all" => ClusterOp::All,
            _ => return None,
        })
    }

    /// Whether the values are bools (`any`, `all`) rather than numbers.
    pub fn is_boolean(self) -> bool {
        matches!(self, ClusterOp::Any | ClusterOp::All)
    }
}
