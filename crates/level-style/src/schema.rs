//! The JSON Schema of the format, generated with schemars from serde types that mirror the document.
//!
//! The mirror types only exist for the schema (and a test that deserializes styles with them). Loading uses the
//! diagnostic parser in `parse.rs`, which reports every problem with its location; tests check that both agree on
//! the keys.

use std::borrow::Cow;
use std::collections::BTreeMap;

use schemars::{JsonSchema, Schema, SchemaGenerator, generate::SchemaSettings, json_schema};
use serde::{Deserialize, Serialize};

use crate::layers::{
    LayerType, RawBackgroundPaint, RawCircleLayout, RawCirclePaint, RawFillLayout, RawFillPaint, RawLineLayout,
    RawLinePaint, RawSymbolLayout, RawSymbolPaint, Shadow, TextBackground,
};
use crate::model::ClusterOp;
use crate::spec::PropertySpec;

/// The JSON Schema (draft-07) of Level Style documents, with descriptions, defaults and ranges.
///
/// `styles/level-style.schema.json` is this schema; a test keeps it up to date.
pub fn json_schema() -> serde_json::Value {
    let generator = SchemaGenerator::new(SchemaSettings::draft07());
    let mut schema = generator.into_root_schema_for::<RawStyle>().to_value();
    if let Some(object) = schema.as_object_mut() {
        object.insert("$id".into(), "https://level.monogon.dev/schemas/level-style-v1.json".into());
        object.insert("title".into(), "Level Style v1".into());
    }
    strip_nulls(&mut schema);
    add_property_metadata(&mut schema);
    add_markdown_descriptions(&mut schema);
    schema
}

/// Removes the `null` alternative schemars adds for `Option` fields: a style never needs to write `null`, and
/// editors would otherwise suggest it.
fn strip_nulls(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            if let Some(serde_json::Value::Array(types)) = object.get_mut("type") {
                types.retain(|t| t != "null");
                if types.len() == 1 {
                    let only = types.remove(0);
                    object.insert("type".into(), only);
                }
            }
            let null = serde_json::json!({ "type": "null" });
            let mut replacement = None;
            if let Some(serde_json::Value::Array(options)) = object.get("anyOf")
                && options.len() == 2
                && options.contains(&null)
                && let Some(other) = options.iter().find(|o| **o != null)
            {
                replacement = Some(other.clone());
            }
            if let Some(other) = replacement {
                object.remove("anyOf");
                match other {
                    serde_json::Value::Object(inner) if inner.contains_key("$ref") => {
                        object.insert("allOf".into(), serde_json::Value::Array(vec![inner.into()]));
                    }
                    serde_json::Value::Object(inner) => {
                        for (key, v) in inner {
                            object.entry(key).or_insert(v);
                        }
                    }
                    other => {
                        object.insert("anyOf".into(), serde_json::Value::Array(vec![other]));
                    }
                }
            }
            for (key, child) in object.iter_mut() {
                if key != "default" && key != "const" {
                    strip_nulls(child);
                }
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(strip_nulls),
        _ => {}
    }
}

/// [`json_schema()`] as pretty-printed JSON with sorted keys and a trailing newline: the content of
/// `styles/level-style.schema.json`.
pub fn json_schema_string() -> String {
    let mut text = serde_json::to_string_pretty(&sorted(json_schema())).unwrap_or_default();
    text.push('\n');
    text
}

/// Adds `default`, `minimum` and `maximum` from the property tables.
fn add_property_metadata(schema: &mut serde_json::Value) {
    let Some(definitions) = schema.get_mut("definitions").and_then(serde_json::Value::as_object_mut) else { return };
    let mut apply = |definition: &str, specs: &mut dyn Iterator<Item = &PropertySpec>| {
        let Some(properties) = definitions
            .get_mut(definition)
            .and_then(|d| d.get_mut("properties"))
            .and_then(serde_json::Value::as_object_mut)
        else {
            return;
        };
        for spec in specs {
            let Some(property) = properties.get_mut(spec.name).and_then(serde_json::Value::as_object_mut) else {
                continue;
            };
            if spec.default != "null"
                && let Ok(default) = serde_json::from_str::<serde_json::Value>(spec.default)
            {
                property.insert("default".into(), default);
            }
            if spec.min.is_finite() {
                property.insert("minimum".into(), spec.min.into());
            }
            if spec.max.is_finite() {
                property.insert("maximum".into(), spec.max.into());
            }
        }
    };
    for layer_type in LayerType::ALL {
        apply(&layer_definition(layer_type), &mut layer_type.properties().into_iter());
    }
    apply("TextBackground", &mut TextBackground::PROPERTIES.iter());
    apply("Shadow", &mut Shadow::PROPERTIES.iter());
}

/// The schema definition name of a layer type.
pub(crate) fn layer_definition(layer_type: LayerType) -> String {
    match layer_type {
        LayerType::Background => "BackgroundLayer",
        LayerType::Fill => "FillLayer",
        LayerType::Line => "LineLayer",
        LayerType::Symbol => "SymbolLayer",
        LayerType::Circle => "CircleLayer",
    }
    .to_string()
}

/// Copies every `description` into `markdownDescription`, which VS Code renders with formatting.
fn add_markdown_descriptions(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(object) => {
            if let Some(serde_json::Value::String(description)) = object.get("description") {
                let description = unwrap_lines(description);
                object.insert("description".into(), description.clone().into());
                object.insert("markdownDescription".into(), description.into());
            }
            for (key, child) in object.iter_mut() {
                // `properties`, `definitions` and friends map names to schemas; `default`/`const` hold data.
                if key != "default" && key != "const" && key != "examples" {
                    add_markdown_descriptions(child);
                }
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(add_markdown_descriptions),
        _ => {}
    }
}

/// Joins lines wrapped in doc comments into paragraphs.
pub(crate) fn unwrap_lines(text: &str) -> String {
    text.split(
        "

",
    )
    .map(|paragraph| paragraph.split_whitespace().collect::<Vec<_>>().join(" "))
    .filter(|p| !p.is_empty())
    .collect::<Vec<_>>()
    .join(
        "

",
    )
}

/// Sorts object keys recursively, so the file is stable whatever serde_json's map ordering.
fn sorted(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(object) => {
            let entries: BTreeMap<String, serde_json::Value> =
                object.into_iter().map(|(k, v)| (k, sorted(v))).collect();
            serde_json::Value::Object(entries.into_iter().collect())
        }
        serde_json::Value::Array(items) => serde_json::Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Value types

/// An expression: a string, or an array of strings joined with line breaks.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Expr {
    Line(String),
    Lines(Vec<String>),
}

impl JsonSchema for Expr {
    fn schema_name() -> Cow<'static, str> {
        "Expression".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "An expression (docs/STYLE.md §9), such as `rank < 3 ? 4 : 2`, `@water` or `localized_name()`. An array of strings is one expression written over several lines.",
            "anyOf": [
                { "type": "string", "minLength": 1 },
                { "type": "array", "items": { "type": "string" }, "minItems": 1 }
            ]
        })
    }
}

macro_rules! value_type {
    ($(#[doc = $doc:literal])* $name:ident { $($variant:ident($ty:ty)),+ } => $schema:expr) => {
        $(#[doc = $doc])*
        #[derive(Clone, Debug, Serialize, Deserialize)]
        #[serde(untagged)]
        pub(crate) enum $name {
            $( $variant($ty), )+
        }

        impl JsonSchema for $name {
            fn inline_schema() -> bool {
                true
            }

            fn schema_name() -> Cow<'static, str> {
                stringify!($name).into()
            }

            fn json_schema(generator: &mut SchemaGenerator) -> Schema {
                let expression = generator.subschema_for::<Expr>();
                let make: fn(Schema) -> Schema = $schema;
                make(expression)
            }
        }
    };
}

value_type! {
    /// A number, or an expression that produces one.
    NumberValue { Number(f64), Expression(Expr) } => |expression| json_schema!({
        "anyOf": [{ "type": "number" }, expression]
    })
}

value_type! {
    /// A colour: `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb()`, `rgba()`, `hsl()`, `hsla()`, a palette token `@name`,
    /// or an expression that produces a colour.
    ColorValue { Expression(Expr) } => |expression| json_schema!({
        "anyOf": [
            { "type": "string", "format": "color-hex", "pattern": "^#([0-9a-fA-F]{3,4}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$" },
            expression
        ]
    })
}

value_type! {
    /// A string expression. Literal text is quoted inside it: `"'Hello'"`.
    StringExpression { Expression(Expr) } => |expression| json_schema!({
        "anyOf": [expression]
    })
}

value_type! {
    /// `[x, y]`, or an expression that produces it.
    PairValue { Pair([f64; 2]), Expression(Expr) } => |expression| json_schema!({
        "anyOf": [
            { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
            expression
        ]
    })
}

value_type! {
    /// A list of numbers, or an expression that produces one.
    NumberListValue { List(Vec<f64>), Expression(Expr) } => |expression| json_schema!({
        "anyOf": [
            { "type": "array", "items": { "type": "number", "minimum": 0 }, "minItems": 1, "maxItems": 8 },
            expression
        ]
    })
}

value_type! {
    /// `true` (all features), `false` (none), or a Bool expression.
    FilterValue { Bool(bool), Expression(Expr) } => |expression| json_schema!({
        "anyOf": [{ "type": "boolean" }, expression]
    })
}

/// A keyword, or an expression that produces one.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum KeywordValue<K> {
    Keyword(K),
    Expression(Expr),
}

impl<K: JsonSchema> JsonSchema for KeywordValue<K> {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        format!("KeywordValue_{}", K::schema_name()).into()
    }

    fn schema_id() -> Cow<'static, str> {
        format!("{}::KeywordValue<{}>", module_path!(), K::schema_id()).into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let keyword = generator.subschema_for::<K>();
        let expression = generator.subschema_for::<Expr>();
        json_schema!({ "anyOf": [keyword, expression] })
    }
}

/// A font stack: font names tried in order.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct FontStack(Vec<String>);

impl JsonSchema for FontStack {
    fn inline_schema() -> bool {
        true
    }

    fn schema_name() -> Cow<'static, str> {
        "FontStack".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "Font names, tried in order for each character.",
            "type": "array",
            "items": { "type": "string", "minLength": 1 },
            "minItems": 1
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The document

/// A Level Style v1 document: sources, fonts, palette, themes and layers. See docs/STYLE.md.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename = "LevelStyle")]
#[schemars(extend("additionalProperties" = false))]
pub(crate) struct RawStyle {
    /// The JSON Schema of this document, for editors. Ignored by Level.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    schema: Option<String>,
    /// The format version: always 1.
    #[schemars(range(min = 1, max = 1))]
    version: u32,
    /// A human-readable name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// Free-form data for tools. Level ignores it and keeps it verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    metadata: Option<serde_json::Value>,
    /// Data sources, by id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sources: Option<BTreeMap<String, RawSource>>,
    /// Font stacks, by name. Symbol layers refer to them with `font`; the stack named `default` is used when a layer
    /// sets no font.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fonts: Option<BTreeMap<String, FontStack>>,
    /// The base palette: token → colour. Anything that takes a colour can use a token as `@name`. Values may refer to
    /// other tokens, like `mix(@water, #000000, 0.1)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("propertyNames" = { "pattern": "^[A-Za-z_][A-Za-z0-9_]*$" }))]
    colors: Option<BTreeMap<String, ColorValue>>,
    /// Themes: theme name → palette overrides. A theme can only override tokens defined in `colors`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    themes: Option<BTreeMap<String, BTreeMap<String, ColorValue>>>,
    /// The default duration of paint transitions, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 300))]
    transition: Option<u32>,
    /// The layers, drawn in order: the first layer is at the bottom.
    layers: Vec<RawLayer>,
}

/// A data source.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged, rename = "Source")]
pub(crate) enum RawSource {
    /// Vector tiles.
    Vector(RawVectorSource),
    /// GeoJSON.
    GeoJson(RawGeoJsonSource),
}

/// A `type` value that identifies a layer or source type.
macro_rules! tag {
    ($name:ident = $value:literal) => {
        #[derive(Clone, Copy, Debug, Serialize, Deserialize)]
        pub(crate) enum $name {
            #[serde(rename = $value)]
            Tag,
        }

        impl JsonSchema for $name {
            fn inline_schema() -> bool {
                true
            }

            fn schema_name() -> Cow<'static, str> {
                stringify!($name).into()
            }

            fn json_schema(_: &mut SchemaGenerator) -> Schema {
                json_schema!({ "type": "string", "const": $value })
            }
        }
    };
}

tag!(VectorTag = "vector");
tag!(GeoJsonTag = "geojson");
tag!(BackgroundTag = "background");
tag!(FillTag = "fill");
tag!(LineTag = "line");
tag!(SymbolTag = "symbol");
tag!(CircleTag = "circle");

/// Mapbox Vector Tiles from a TileJSON URL or URL templates. Exactly one of `tilejson` and `tiles` is required.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename = "VectorSource")]
#[schemars(extend("additionalProperties" = false))]
pub(crate) struct RawVectorSource {
    /// The source type: `"vector"`.
    #[serde(rename = "type")]
    kind: VectorTag,
    /// The URL of a TileJSON document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tilejson: Option<String>,
    /// Tile URL templates, each with `{z}`, `{x}` and `{y}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    tiles: Option<Vec<String>>,
    /// The lowest zoom with tiles (TileJSON's, or 0 for templates).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 30))]
    minzoom: Option<u8>,
    /// The highest zoom with tiles (TileJSON's, or 14 for templates). Beyond it, tiles are over-zoomed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 30))]
    maxzoom: Option<u8>,
    /// `[west, south, east, north]` in degrees. No tiles are requested outside.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bounds: Option<[f64; 4]>,
    /// Attribution text (may contain HTML links).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attribution: Option<String>,
}

/// GeoJSON data from a URL or inline, tiled on the device, optionally clustered.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename = "GeoJsonSource")]
#[schemars(extend("additionalProperties" = false))]
pub(crate) struct RawGeoJsonSource {
    /// The source type: `"geojson"`.
    #[serde(rename = "type")]
    kind: GeoJsonTag,
    /// A URL, or an inline GeoJSON object (`FeatureCollection`, `Feature` or a geometry).
    data: RawGeoJsonData,
    /// Group nearby points into clusters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    cluster: Option<bool>,
    /// The cluster radius, in dp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0), extend("default" = 50))]
    cluster_radius: Option<f64>,
    /// The highest zoom that clusters points (default: `max_zoom - 1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 24))]
    cluster_max_zoom: Option<u8>,
    /// Aggregated cluster properties, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cluster_properties: Option<BTreeMap<String, RawClusterProperty>>,
    /// A property to use as the feature id, instead of the GeoJSON `id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    promote_id: Option<String>,
    /// The highest zoom the data is tiled at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 24), extend("default" = 18))]
    max_zoom: Option<u8>,
    /// Douglas–Peucker simplification tolerance, in dp at each zoom.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0), extend("default" = 0.375))]
    tolerance: Option<f64>,
    /// Tile buffer in dp (a tile is 512 dp wide).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 512), extend("default" = 128))]
    buffer: Option<u32>,
    /// Attribution text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attribution: Option<String>,
}

/// A URL, or an inline GeoJSON object.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged, rename = "GeoJsonData")]
pub(crate) enum RawGeoJsonData {
    /// A URL.
    Url(String),
    /// Inline GeoJSON.
    Inline(serde_json::Map<String, serde_json::Value>),
}

/// An aggregated cluster property.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename = "ClusterProperty")]
#[schemars(extend("additionalProperties" = false))]
pub(crate) struct RawClusterProperty {
    /// How the values of a cluster's points are combined.
    op: ClusterOp,
    /// The value per point: a Number expression for `sum`, `min` and `max`, a Bool expression for `any` and `all`.
    value: Expr,
}

// ---------------------------------------------------------------------------------------------------------------
// Layers

/// A layer. Its `type` decides which properties it has.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged, rename = "Layer")]
#[expect(clippy::large_enum_variant, reason = "only built to generate the schema and to check it in tests")]
pub(crate) enum RawLayer {
    /// A background layer.
    Background(RawBackgroundLayer),
    /// A fill layer.
    Fill(RawFillLayer),
    /// A line layer.
    Line(RawLineLayer),
    /// A symbol layer.
    Symbol(RawSymbolLayer),
    /// A circle layer.
    Circle(RawCircleLayer),
}

/// Fields every layer has.
#[derive(Serialize, Deserialize, JsonSchema)]
pub(crate) struct RawLayerBase {
    /// The layer's unique id.
    id: String,
    /// The layer is drawn when `minzoom <= zoom < maxzoom`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 24), extend("default" = 0))]
    minzoom: Option<f64>,
    /// The layer is drawn when `minzoom <= zoom < maxzoom`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 0, max = 24), extend("default" = 24))]
    maxzoom: Option<f64>,
    /// Hidden layers aren't drawn, and their tiles aren't built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    visible: Option<bool>,
    /// The paint transition for this layer, in ms (default: the style's `transition`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transition: Option<u32>,
}

/// Fields of layers that draw features.
#[derive(Serialize, Deserialize, JsonSchema)]
pub(crate) struct RawFeatureFields {
    /// The id of the source to draw.
    source: String,
    /// The tile layer to read: required for vector sources, not allowed for GeoJSON sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_layer: Option<String>,
    /// Which features to draw: a Bool expression that may use `zoom` and feature data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    filter: Option<FilterValue>,
    /// Include this layer's features in click hit tests and events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    interactive: Option<bool>,
    /// Report the layer's visible features to accessibility services.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accessibility: Option<RawAccessibility>,
}

/// Accessibility information for a layer's features.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename = "Accessibility")]
#[schemars(extend("additionalProperties" = false))]
pub(crate) struct RawAccessibility {
    /// The label reported for each visible feature: a String expression, such as `name + ', café'`.
    label: StringExpression,
}

/// A `background` layer: fills the whole map.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename = "BackgroundLayer")]
#[schemars(extend("additionalProperties" = false))]
pub(crate) struct RawBackgroundLayer {
    /// The layer type: `"background"`.
    #[serde(rename = "type")]
    kind: BackgroundTag,
    #[serde(flatten)]
    base: RawLayerBase,
    #[serde(flatten)]
    paint: RawBackgroundPaint,
}

macro_rules! feature_layer {
    (
        $(#[doc = $doc:literal])* $name:ident = $schema_name:literal, $tag:ident = $type_name:literal,
        $($group:ident: $raw:ty),+
    ) => {
        $(#[doc = $doc])*
        #[derive(Serialize, Deserialize, JsonSchema)]
        #[serde(rename = $schema_name)]
        #[schemars(extend("additionalProperties" = false))]
        pub(crate) struct $name {
            #[doc = concat!("The layer type: `\"", $type_name, "\"`.")]
            #[serde(rename = "type")]
            kind: $tag,
            #[serde(flatten)]
            base: RawLayerBase,
            #[serde(flatten)]
            features: RawFeatureFields,
            $(
                #[serde(flatten)]
                $group: $raw,
            )+
        }
    };
}

feature_layer!(
    /// A `fill` layer: filled polygons.
    RawFillLayer = "FillLayer", FillTag = "fill", paint: RawFillPaint, layout: RawFillLayout
);
feature_layer!(
    /// A `line` layer: stroked lines.
    RawLineLayer = "LineLayer", LineTag = "line", paint: RawLinePaint, layout: RawLineLayout
);
feature_layer!(
    /// A `symbol` layer: text and icons.
    RawSymbolLayer = "SymbolLayer", SymbolTag = "symbol", layout: RawSymbolLayout, paint: RawSymbolPaint
);
feature_layer!(
    /// A `circle` layer: circles at points.
    RawCircleLayer = "CircleLayer", CircleTag = "circle", paint: RawCirclePaint, layout: RawCircleLayout
);

/// Deserializes a document with the mirror types (for tests: the mirror must accept every valid style).
#[doc(hidden)]
pub fn deserialize_with_mirror(text: &str) -> Result<(), String> {
    let options = crate::parse::parse_options();
    jsonc_parser::parse_to_serde_value::<RawStyle>(text, &options).map(|_| ()).map_err(|e| e.to_string())
}
