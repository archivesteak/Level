//! Loading a style document.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::Arc;

use jsonc_parser::ast;
use jsonc_parser::errors::ParseErrorKind;
use jsonc_parser::{CollectOptions, ParseOptions};

use crate::diag::{DiagnosticKind, StyleError};
use crate::expr::compile::CompileOptions;
use crate::expr::node::Node;
use crate::layers::{LayerKind, LayerType, report_unknown_key, unknown_key};
use crate::model::{
    Accessibility, ClusterOp, ClusterProperty, GeoJsonData, GeoJsonSource, Layer, Source, Style, TileSource,
    VectorSource,
};
use crate::property::SetOutcome;
use crate::reader::{Env, Reader, SourceShape, Usage, describe, name_range, span, to_json};
use crate::spec::{PropertyKind, PropertySpec};
use crate::suggest::did_you_mean;
use crate::{Color, EvalClass, EvalContext, Expression, Palette, Property, Type};

/// The top-level keys, in the order they are processed.
pub(crate) const TOP_LEVEL_KEYS: &[&str] =
    &["$schema", "version", "name", "metadata", "transition", "sources", "fonts", "colors", "themes", "layers"];

/// Keys every layer can have (some only for layers with features).
pub(crate) const COMMON_LAYER_KEYS: &[&str] = &[
    "id",
    "type",
    "source",
    "source_layer",
    "filter",
    "minzoom",
    "maxzoom",
    "visible",
    "transition",
    "interactive",
    "accessibility",
];

pub(crate) const VECTOR_SOURCE_KEYS: &[&str] =
    &["type", "tilejson", "tiles", "minzoom", "maxzoom", "bounds", "attribution"];

pub(crate) const GEOJSON_SOURCE_KEYS: &[&str] = &[
    "type",
    "data",
    "cluster",
    "cluster_radius",
    "cluster_max_zoom",
    "cluster_properties",
    "promote_id",
    "max_zoom",
    "tolerance",
    "buffer",
    "attribution",
];

/// Cluster property names Level sets itself.
const RESERVED_CLUSTER_PROPERTIES: [&str; 4] = ["cluster", "cluster_id", "point_count", "point_count_abbreviated"];

/// JSONC: comments and trailing commas, and nothing else beyond JSON.
pub(crate) fn parse_options() -> ParseOptions {
    ParseOptions {
        allow_comments: true,
        allow_trailing_commas: true,
        allow_loose_object_property_names: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
    }
}

/// Parses JSONC into a syntax tree, reporting a syntax error.
pub(crate) fn parse_json<'s>(r: &mut Reader<'s>, what: &str) -> Option<ast::Value<'s>> {
    match jsonc_parser::parse_to_ast(r.src, &CollectOptions::default(), &parse_options()) {
        Ok(result) => match result.value {
            Some(value) => Some(value),
            None => {
                r.error(DiagnosticKind::JsonSyntax, 0..0, format!("the {what} is empty"));
                None
            }
        },
        Err(error) => {
            let range = error.range();
            let (message, hint) = describe_syntax_error(error.kind());
            r.error(DiagnosticKind::JsonSyntax, range.start..range.end, message).hint = hint;
            None
        }
    }
}

fn describe_syntax_error(kind: &ParseErrorKind) -> (String, Option<String>) {
    let (message, hint): (&str, Option<&str>) = match kind {
        ParseErrorKind::SingleQuotedStringsNotAllowed => (
            "JSON strings use double quotes",
            Some("single quotes are for strings inside expressions: \"text\": \"'Hello'\""),
        ),
        ParseErrorKind::UnexpectedWord => (
            "unexpected word",
            Some(
                "keys and strings need double quotes, and values are true, false, null, numbers, strings, arrays or objects",
            ),
        ),
        ParseErrorKind::ExpectedStringObjectProperty => ("expected a key in double quotes", None),
        ParseErrorKind::HexadecimalNumbersNotAllowed => {
            ("hexadecimal numbers aren't allowed", Some("write colours as strings: \"#ff8800\""))
        }
        ParseErrorKind::UnaryPlusNumbersNotAllowed => ("numbers can't start with `+`", None),
        ParseErrorKind::ExpectedComma => ("expected `,`", Some("separate values and key/value pairs with commas")),
        ParseErrorKind::ExpectedColonAfterObjectKey => ("expected `:` after the key", None),
        ParseErrorKind::UnterminatedObject => ("this object is never closed", Some("add the missing `}`")),
        ParseErrorKind::UnterminatedArray => ("this array is never closed", Some("add the missing `]`")),
        ParseErrorKind::UnterminatedCommentBlock => ("this comment is never closed", Some("add the missing `*/`")),
        ParseErrorKind::MultipleRootJsonValues => ("unexpected text after the document", None),
        ParseErrorKind::NestingDepthExceeded => ("the document nests too deeply", None),
        other => {
            let text = other.to_string();
            let mut chars = text.chars();
            let lowered = match chars.next() {
                Some(first) => first.to_lowercase().chain(chars).collect(),
                None => text,
            };
            return (lowered, None);
        }
    };
    (message.to_string(), hint.map(str::to_string))
}

impl Style {
    /// Loads a style from JSONC text.
    ///
    /// Every problem is reported at once: on failure, the error lists all errors and warnings, each with a JSON
    /// path, line and column, and a hint. On success, warnings are available from [`Style::warnings`].
    ///
    /// # Errors
    ///
    /// A [`StyleError`] with every diagnostic, when there is at least one error. Its `Display` renders them like a
    /// compiler would, with source snippets.
    pub fn from_jsonc(text: &str) -> Result<Style, StyleError> {
        let mut r = Reader::new(text, Env::default());
        let style = parse_style(&mut r);
        match style {
            Some(mut style) if !r.has_errors() => {
                style.warnings = std::mem::take(&mut r.diagnostics);
                style.warnings.sort_by_key(|d| (d.span.start, d.span.end));
                Ok(style)
            }
            _ => Err(StyleError::new(r.diagnostics, text)),
        }
    }
}

impl Style {
    /// Compiles an expression in the context of this style, checking palette tokens against its palette.
    ///
    /// Useful for runtime queries such as "features of this source that match a filter".
    ///
    /// # Errors
    ///
    /// Every syntax and type error in `source`, and unknown palette tokens, with positions into `source`.
    pub fn compile_expression(&self, source: &str, expected: Type) -> Result<Expression, StyleError> {
        let mut r = Reader::new(source, self.env());
        let expression = r.expression_whole(&CompileOptions::new(expected), EvalClass::ALL, Usage::Standalone);
        match expression {
            Some(expression) if !r.has_errors() => Ok(expression),
            _ => Err(StyleError::new(r.diagnostics, source)),
        }
    }
}

fn parse_style(r: &mut Reader<'_>) -> Option<Style> {
    let root_value = parse_json(r, "style")?;
    let root = r.expect_object(&root_value, "a style")?;
    r.check_duplicate_keys(root);

    let mut top: BTreeMap<&str, &ast::ObjectProp<'_>> = BTreeMap::new();
    for prop in &root.properties {
        let key = prop.name.as_str();
        if TOP_LEVEL_KEYS.contains(&key) {
            top.entry(key).or_insert(prop);
        } else {
            unknown_key(r, key, name_range(&prop.name), "the style", TOP_LEVEL_KEYS.iter().copied(), None);
        }
    }
    let get = |key: &str| top.get(key).map(|p| &p.value);

    let version = match get("version") {
        None => {
            r.error(DiagnosticKind::Version, root.range.start..root.range.start + 1, "missing `version`").hint =
                Some("add \"version\": 1".into());
            None
        }
        Some(value) => r.at_key("version", |r| match value {
            ast::Value::NumberLit(n) if n.value == "1" => Some(1),
            other => {
                let found = match other {
                    ast::Value::NumberLit(n) => n.value.to_string(),
                    other => describe(other).to_string(),
                };
                r.error(DiagnosticKind::Version, span(other), format!("unsupported version {found}")).hint =
                    Some("this build reads Level Style version 1: \"version\": 1".into());
                None
            }
        }),
    };
    if let Some(value) = get("$schema") {
        r.at_key("$schema", |r| r.expect_string(value, "`$schema`"));
    }
    let name = get("name").and_then(|v| r.at_key("name", |r| r.expect_string(v, "`name`").map(str::to_string)));
    let metadata = get("metadata").map_or(serde_json::Value::Null, to_json);
    let transition_ms = match get("transition") {
        Some(v) => r.at_key("transition", |r| r.expect_integer(v, "`transition`", 0, u32::MAX)).unwrap_or(300),
        None => 300,
    };

    let sources = match get("sources") {
        Some(value) => r.at_key("sources", |r| parse_sources(r, value)),
        None => BTreeMap::new(),
    };
    r.env.sources = sources
        .iter()
        .map(|(id, s)| {
            (id.clone(), if matches!(s, Source::Vector(_)) { SourceShape::Vector } else { SourceShape::GeoJson })
        })
        .collect();

    let fonts = match get("fonts") {
        Some(value) => r.at_key("fonts", |r| parse_fonts(r, value)),
        None => BTreeMap::new(),
    };
    r.env.fonts = fonts.keys().cloned().collect();

    let (colors, themes) = parse_palettes(r, get("colors"), get("themes"));
    r.env.palette = Some(colors.names().clone());

    let layers = match get("layers") {
        Some(value) => r.at_key("layers", |r| parse_layers(r, value)),
        None => {
            r.error(DiagnosticKind::MissingKey, root.range.start..root.range.start + 1, "missing `layers`").hint =
                Some("add \"layers\": [] with the layers to draw, bottom first".into());
            Vec::new()
        }
    };

    Some(Style {
        version: version?,
        name,
        metadata,
        sources,
        fonts,
        colors,
        themes,
        transition_ms,
        layers,
        warnings: Vec::new(),
    })
}

// ---------------------------------------------------------------------------------------------------------------
// Sources

fn parse_sources(r: &mut Reader<'_>, value: &ast::Value<'_>) -> BTreeMap<String, Source> {
    let mut out = BTreeMap::new();
    let Some(object) = r.expect_object(value, "`sources`") else { return out };
    r.check_duplicate_keys(object);
    for prop in &object.properties {
        let id = prop.name.as_str();
        if let Some(source) = r.at_key(id, |r| parse_source(r, &prop.value)) {
            out.entry(id.to_string()).or_insert(source);
        }
    }
    out
}

/// Parses one source object.
pub(crate) fn parse_source(r: &mut Reader<'_>, value: &ast::Value<'_>) -> Option<Source> {
    let object = r.expect_object(value, "a source")?;
    r.check_duplicate_keys(object);
    let Some(type_prop) = object.get("type") else {
        r.error(DiagnosticKind::MissingKey, span(value), "a source needs a `type`").hint =
            Some("\"type\": \"vector\" or \"type\": \"geojson\"".into());
        return None;
    };
    let type_name = r.at_key("type", |r| r.expect_string(&type_prop.value, "`type`"))?;
    match type_name {
        "vector" => parse_vector_source(r, object),
        "geojson" => parse_geojson_source(r, object),
        "raster" | "pmtiles" => {
            r.at_key("type", |r| {
                r.error(
                    DiagnosticKind::Unsupported,
                    span(&type_prop.value),
                    format!("{type_name} sources aren't supported yet"),
                )
                .hint = Some(format!(
                    "\"{type_name}\" is reserved for a later version of Level Style; use \"vector\" or \"geojson\""
                ));
            });
            None
        }
        other => {
            let hint = match did_you_mean(other, ["vector", "geojson"]) {
                Some(best) => format!("did you mean \"{best}\"?"),
                None => "use \"vector\" or \"geojson\"".to_string(),
            };
            r.at_key("type", |r| {
                r.error(
                    DiagnosticKind::InvalidValue,
                    span(&type_prop.value),
                    format!("unknown source type \"{other}\""),
                )
                .hint = Some(hint);
            });
            None
        }
    }
}

/// Iterates an object's properties, resolving deprecated hyphenated spellings, and reports unknown keys.
fn for_each_key<'v, 'a>(
    r: &mut Reader<'_>,
    object: &'v ast::Object<'a>,
    known: &'static [&'static str],
    what: &str,
    mut f: impl FnMut(&mut Reader<'_>, &'static str, &'v ast::ObjectProp<'a>),
) {
    for prop in &object.properties {
        let key = prop.name.as_str();
        if let Some(&canonical) = known.iter().find(|k| **k == key) {
            f(r, canonical, prop);
        } else if let Some(&canonical) = known.iter().find(|k| **k == key.replace('-', "_")) {
            deprecated_spelling(r, key, canonical, name_range(&prop.name));
            if object.get(canonical).is_none() {
                f(r, canonical, prop);
            }
        } else {
            unknown_key(r, key, name_range(&prop.name), what, known.iter().copied(), None);
        }
    }
}

fn deprecated_spelling(r: &mut Reader<'_>, key: &str, canonical: &str, range: Range<usize>) {
    r.at_key(key, |r| {
        r.warn(DiagnosticKind::Deprecated, range, format!("`{key}` is a legacy spelling of `{canonical}`")).hint =
            Some(format!("Level Style keys use underscores: `{canonical}`"));
    });
}

fn parse_vector_source(r: &mut Reader<'_>, object: &ast::Object<'_>) -> Option<Source> {
    let mut ok = true;
    let mut tilejson: Option<String> = None;
    let mut templates: Option<Vec<String>> = None;
    let mut source = VectorSource {
        tiles: TileSource::Templates(Vec::new()),
        minzoom: None,
        maxzoom: None,
        bounds: None,
        attribution: None,
    };
    for prop in &object.properties {
        let key = prop.name.as_str();
        let value = &prop.value;
        let canonical = match key {
            "url" => {
                r.at_key(key, |r| {
                    r.warn(
                        DiagnosticKind::Deprecated,
                        name_range(&prop.name),
                        "`url` is a legacy spelling of `tilejson`",
                    )
                    .hint = Some("use \"tilejson\": \"https://…\"".into());
                });
                if object.get("tilejson").is_some() {
                    continue;
                }
                "tilejson"
            }
            other => match VECTOR_SOURCE_KEYS.iter().find(|k| **k == other.replace('-', "_")) {
                Some(&k) if k != other => {
                    deprecated_spelling(r, other, k, name_range(&prop.name));
                    k
                }
                Some(&k) => k,
                None => {
                    let geojson_only = GEOJSON_SOURCE_KEYS.contains(&other).then_some("GeoJSON sources");
                    unknown_key(
                        r,
                        other,
                        name_range(&prop.name),
                        "a vector source",
                        VECTOR_SOURCE_KEYS.iter().copied(),
                        geojson_only,
                    );
                    continue;
                }
            },
        };
        let parsed = r.at_key(canonical, |r| -> Option<()> {
            match canonical {
                "type" => {}
                "tilejson" => tilejson = Some(r.expect_nonempty_string(value, "`tilejson`")?.to_string()),
                "tiles" => templates = Some(parse_templates(r, value)?),
                "minzoom" => source.minzoom = Some(u8::try_from(r.expect_integer(value, "`minzoom`", 0, 30)?).ok()?),
                "maxzoom" => source.maxzoom = Some(u8::try_from(r.expect_integer(value, "`maxzoom`", 0, 30)?).ok()?),
                "bounds" => source.bounds = Some(parse_bounds(r, value)?),
                _ => source.attribution = Some(r.expect_string(value, "`attribution`")?.to_string()),
            }
            Some(())
        });
        ok &= parsed.is_some();
    }
    source.tiles = match (tilejson, templates) {
        (Some(url), None) => TileSource::TileJson(url),
        (None, Some(templates)) => TileSource::Templates(templates),
        (Some(_), Some(_)) => {
            r.error(
                DiagnosticKind::InvalidValue,
                object.range.start..object.range.start + 1,
                "a vector source takes `tilejson` or `tiles`, not both",
            )
            .hint = Some("keep `tilejson` to follow the tile set's updates, or `tiles` for fixed URL templates".into());
            return None;
        }
        (None, None) => {
            if ok {
                r.error(
                    DiagnosticKind::MissingKey,
                    object.range.start..object.range.start + 1,
                    "a vector source needs `tilejson` or `tiles`",
                )
                .hint = Some("\"tilejson\": \"https://tiles.openfreemap.org/planet\"".into());
            }
            return None;
        }
    };
    if let (Some(min), Some(max)) = (source.minzoom, source.maxzoom)
        && min > max
    {
        let range = object.get("maxzoom").map_or(object.range.start..object.range.start + 1, |p| span(&p.value));
        r.at_key("maxzoom", |r| {
            r.error(DiagnosticKind::InvalidValue, range, format!("`maxzoom` ({max}) is below `minzoom` ({min})"));
        });
        return None;
    }
    ok.then_some(Source::Vector(source))
}

fn parse_templates(r: &mut Reader<'_>, value: &ast::Value<'_>) -> Option<Vec<String>> {
    let ast::Value::Array(array) = value else {
        r.error(
            DiagnosticKind::TypeMismatch,
            span(value),
            format!("`tiles` must be an array of URL templates, found {}", describe(value)),
        );
        return None;
    };
    if array.elements.is_empty() {
        r.error(DiagnosticKind::InvalidValue, span(value), "`tiles` needs at least one URL template");
        return None;
    }
    let mut out = Vec::new();
    for (i, element) in array.elements.iter().enumerate() {
        let template = r.at_index(i, |r| {
            let url = r.expect_nonempty_string(element, "a tile URL template")?;
            let missing: Vec<&str> = ["{z}", "{x}", "{y}"].into_iter().filter(|p| !url.contains(p)).collect();
            if !missing.is_empty() {
                r.error(
                    DiagnosticKind::InvalidValue,
                    span(element),
                    format!("the tile URL template is missing {}", missing.join(", ")),
                )
                .hint = Some("templates look like https://example.com/{z}/{x}/{y}.pbf".into());
                return None;
            }
            Some(url.to_string())
        });
        out.push(template?);
    }
    Some(out)
}

fn parse_bounds(r: &mut Reader<'_>, value: &ast::Value<'_>) -> Option<[f64; 4]> {
    let numbers: Option<Vec<f64>> = match value {
        ast::Value::Array(a) if a.elements.len() == 4 => a
            .elements
            .iter()
            .map(|e| match e {
                ast::Value::NumberLit(n) => crate::reader::number_value(n),
                _ => None,
            })
            .collect(),
        _ => None,
    };
    let Some(b) = numbers else {
        r.error(DiagnosticKind::TypeMismatch, span(value), "`bounds` must be [west, south, east, north] in degrees");
        return None;
    };
    let lon = |v: f64| (-180.0..=180.0).contains(&v);
    let lat = |v: f64| (-90.0..=90.0).contains(&v);
    if !(lon(b[0]) && lon(b[2]) && lat(b[1]) && lat(b[3])) || b[0] >= b[2] || b[1] >= b[3] {
        r.error(
            DiagnosticKind::InvalidValue,
            span(value),
            "`bounds` must be [west, south, east, north] with west < east and south < north",
        )
        .hint = Some("longitudes are -180 to 180, latitudes -90 to 90".into());
        return None;
    }
    Some([b[0], b[1], b[2], b[3]])
}

fn parse_geojson_source(r: &mut Reader<'_>, object: &ast::Object<'_>) -> Option<Source> {
    let mut ok = true;
    let mut data = None;
    let mut source = GeoJsonSource {
        data: GeoJsonData::Url(String::new()),
        cluster: false,
        cluster_radius: 50.0,
        cluster_max_zoom: 17,
        cluster_properties: BTreeMap::new(),
        promote_id: None,
        max_zoom: 18,
        tolerance: 0.375,
        buffer: 128,
        attribution: None,
    };
    let mut cluster_max_zoom: Option<(u8, Range<usize>)> = None;
    let mut cluster_options: Vec<(&str, Range<usize>)> = Vec::new();
    for_each_key(r, object, GEOJSON_SOURCE_KEYS, "a GeoJSON source", |r, key, prop| {
        let value = &prop.value;
        let parsed = r.at_key(key, |r| -> Option<()> {
            match key {
                "type" => {}
                "data" => data = Some(parse_geojson_data(r, value)?),
                "cluster" => source.cluster = r.expect_bool(value, "`cluster`")?,
                "cluster_radius" => {
                    source.cluster_radius = r.expect_number(value, "`cluster_radius`", 0.0, f64::INFINITY)?;
                    cluster_options.push((key, name_range(&prop.name)));
                }
                "cluster_max_zoom" => {
                    let zoom = u8::try_from(r.expect_integer(value, "`cluster_max_zoom`", 0, 24)?).ok()?;
                    cluster_max_zoom = Some((zoom, span(value)));
                    cluster_options.push((key, name_range(&prop.name)));
                }
                "cluster_properties" => {
                    source.cluster_properties = parse_cluster_properties(r, value)?;
                    cluster_options.push((key, name_range(&prop.name)));
                }
                "promote_id" => source.promote_id = Some(r.expect_nonempty_string(value, "`promote_id`")?.to_string()),
                "max_zoom" => source.max_zoom = u8::try_from(r.expect_integer(value, "`max_zoom`", 0, 24)?).ok()?,
                "tolerance" => source.tolerance = r.expect_number(value, "`tolerance`", 0.0, f64::INFINITY)?,
                "buffer" => source.buffer = r.expect_integer(value, "`buffer`", 0, 512)?,
                _ => source.attribution = Some(r.expect_string(value, "`attribution`")?.to_string()),
            }
            Some(())
        });
        ok &= parsed.is_some();
    });
    let Some(data) = data else {
        if ok && object.get("data").is_none() {
            r.error(
                DiagnosticKind::MissingKey,
                object.range.start..object.range.start + 1,
                "a GeoJSON source needs `data`",
            )
            .hint = Some("a URL, or an inline FeatureCollection".into());
        }
        return None;
    };
    source.data = data;
    source.cluster_max_zoom = source.max_zoom.saturating_sub(1);
    if let Some((zoom, range)) = cluster_max_zoom {
        if zoom >= source.max_zoom && source.max_zoom > 0 {
            r.at_key("cluster_max_zoom", |r| {
                r.error(
                    DiagnosticKind::InvalidValue,
                    range,
                    format!("`cluster_max_zoom` ({zoom}) must be below `max_zoom` ({})", source.max_zoom),
                );
            });
            ok = false;
        }
        source.cluster_max_zoom = zoom;
    }
    if !source.cluster {
        for (key, range) in cluster_options {
            r.at_key(key, |r| {
                r.warn(DiagnosticKind::NoEffect, range, format!("`{key}` has no effect unless `cluster` is true"));
            });
        }
    }
    ok.then_some(Source::GeoJson(source))
}

fn parse_geojson_data(r: &mut Reader<'_>, value: &ast::Value<'_>) -> Option<GeoJsonData> {
    const TYPES: [&str; 9] = [
        "FeatureCollection",
        "Feature",
        "Point",
        "MultiPoint",
        "LineString",
        "MultiLineString",
        "Polygon",
        "MultiPolygon",
        "GeometryCollection",
    ];
    match value {
        ast::Value::StringLit(s) if !s.value.trim().is_empty() => Some(GeoJsonData::Url(s.value.to_string())),
        ast::Value::Object(object) => {
            let type_name = object.get_string("type").map(|s| s.value.as_ref());
            match type_name {
                Some(t) if TYPES.contains(&t) => Some(GeoJsonData::Inline(to_json(value))),
                _ => {
                    r.error(
                        DiagnosticKind::InvalidValue,
                        span(value),
                        "inline `data` must be a GeoJSON object with a `type`",
                    )
                    .hint = Some("such as { \"type\": \"FeatureCollection\", \"features\": [] }".into());
                    None
                }
            }
        }
        other => {
            r.error(
                DiagnosticKind::TypeMismatch,
                span(other),
                format!("`data` must be a URL or a GeoJSON object, found {}", describe(other)),
            );
            None
        }
    }
}

fn parse_cluster_properties(r: &mut Reader<'_>, value: &ast::Value<'_>) -> Option<BTreeMap<String, ClusterProperty>> {
    let object = r.expect_object(value, "`cluster_properties`")?;
    let mut ok = r.check_duplicate_keys(object);
    let mut out = BTreeMap::new();
    for prop in &object.properties {
        let name = prop.name.as_str();
        let parsed = r.at_key(name, |r| -> Option<ClusterProperty> {
            if RESERVED_CLUSTER_PROPERTIES.contains(&name) {
                r.error(
                    DiagnosticKind::InvalidValue,
                    name_range(&prop.name),
                    format!("`{name}` is set by Level on every cluster"),
                )
                .hint = Some("choose another name".into());
                return None;
            }
            let entry = r.expect_object(&prop.value, "a cluster property")?;
            r.check_duplicate_keys(entry);
            let mut op = None;
            let mut value_node = None;
            for field in &entry.properties {
                match field.name.as_str() {
                    "op" => op = r.at_key("op", |r| parse_cluster_op(r, &field.value)),
                    "value" => value_node = Some(&field.value),
                    other => {
                        unknown_key(r, other, name_range(&field.name), "a cluster property", ["op", "value"], None)
                    }
                }
            }
            let range = span(&prop.value);
            let Some(op) = op else {
                if entry.get("op").is_none() {
                    r.error(DiagnosticKind::MissingKey, range, "a cluster property needs an `op`").hint =
                        Some(format!("one of {}", ClusterOp::NAMES.join(", ")));
                }
                return None;
            };
            let Some(value_node) = value_node else {
                r.error(DiagnosticKind::MissingKey, range, "a cluster property needs a `value` expression");
                return None;
            };
            let expected = if op.is_boolean() { Type::Bool } else { Type::Number };
            let expression = r.at_key("value", |r| {
                if !matches!(value_node, ast::Value::StringLit(_) | ast::Value::Array(_)) {
                    r.error(
                        DiagnosticKind::TypeMismatch,
                        span(value_node),
                        format!("`value` must be an expression string, found {}", describe(value_node)),
                    );
                    return None;
                }
                r.expression(value_node, &CompileOptions::new(expected), EvalClass::FEATURE, Usage::Cluster)
            })?;
            Some(ClusterProperty { op, value: expression })
        });
        match parsed {
            Some(property) => {
                out.insert(name.to_string(), property);
            }
            None => ok = false,
        }
    }
    ok.then_some(out)
}

fn parse_cluster_op(r: &mut Reader<'_>, value: &ast::Value<'_>) -> Option<ClusterOp> {
    let name = r.expect_string(value, "`op`")?;
    ClusterOp::from_name(name).or_else(|| {
        let hint = did_you_mean(name, ClusterOp::NAMES).map(|b| format!("did you mean \"{b}\"?"));
        r.error(
            DiagnosticKind::InvalidValue,
            span(value),
            format!("unknown cluster op \"{name}\"; use one of {}", ClusterOp::NAMES.join(", ")),
        )
        .hint = hint;
        None
    })
}

// ---------------------------------------------------------------------------------------------------------------
// Fonts

fn parse_fonts(r: &mut Reader<'_>, value: &ast::Value<'_>) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    let Some(object) = r.expect_object(value, "`fonts`") else { return out };
    r.check_duplicate_keys(object);
    for prop in &object.properties {
        let name = prop.name.as_str();
        let stack = r.at_key(name, |r| -> Option<Vec<String>> {
            if name.trim().is_empty() {
                r.error(DiagnosticKind::InvalidValue, name_range(&prop.name), "font names must not be empty");
                return None;
            }
            let ast::Value::Array(array) = &prop.value else {
                r.error(
                    DiagnosticKind::TypeMismatch,
                    span(&prop.value),
                    format!("a font stack must be an array of font names, found {}", describe(&prop.value)),
                )
                .hint = Some(format!("\"{name}\": [\"Noto Sans Regular\"]"));
                return None;
            };
            if array.elements.is_empty() {
                r.error(DiagnosticKind::InvalidValue, span(&prop.value), "a font stack needs at least one font");
                return None;
            }
            let mut fonts = Vec::new();
            for (i, element) in array.elements.iter().enumerate() {
                fonts.push(r.at_index(i, |r| r.expect_nonempty_string(element, "a font name").map(str::to_string))?);
            }
            Some(fonts)
        });
        if let Some(stack) = stack {
            out.entry(name.to_string()).or_insert(stack);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------------------------
// Palette and themes

/// A palette token definition: its compiled value and where it is.
struct TokenDef {
    expression: Expression,
    range: Range<usize>,
    /// The tokens it refers to.
    refs: BTreeSet<Box<str>>,
}

fn is_token_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_palettes(
    r: &mut Reader<'_>,
    colors: Option<&ast::Value<'_>>,
    themes: Option<&ast::Value<'_>>,
) -> (Palette, BTreeMap<String, Palette>) {
    // Token names come first, so values can refer to any token regardless of order.
    let colors_object = colors.and_then(|v| r.at_key("colors", |r| r.expect_object(v, "`colors`")));
    let mut names: BTreeSet<Box<str>> = BTreeSet::new();
    if let Some(object) = colors_object {
        r.at_key("colors", |r| r.check_duplicate_keys(object));
        for prop in &object.properties {
            let name = prop.name.as_str();
            if is_token_name(name) {
                names.insert(name.into());
            } else {
                r.at_key("colors", |r| {
                    r.at_key(name, |r| {
                        let hint = format!("use letters, digits and _, like `{}`", sanitize_token(name));
                        r.error(
                            DiagnosticKind::InvalidValue,
                            name_range(&prop.name),
                            format!("`{name}` isn't a valid token name"),
                        )
                        .hint = Some(hint);
                    });
                });
            }
        }
    }
    let names: Arc<[Box<str>]> = names.into_iter().collect::<Vec<_>>().into();
    r.env.palette = Some(names.clone());

    let mut base: BTreeMap<Box<str>, TokenDef> = BTreeMap::new();
    if let Some(object) = colors_object {
        r.at_key("colors", |r| {
            for prop in &object.properties {
                let name = prop.name.as_str();
                if !is_token_name(name) || base.contains_key(name) {
                    continue;
                }
                if let Some(def) = r.at_key(name, |r| palette_value(r, &prop.value)) {
                    base.insert(name.into(), def);
                }
            }
        });
    }
    let base_ok = base.len() == names.len();
    let empty = Palette::from_parts(names.clone(), vec![Color::TRANSPARENT; names.len()]);
    let colors = if base_ok {
        r.at_key("colors", |r| resolve(r, &names, &base.iter().map(|(k, v)| (k.clone(), v)).collect(), None))
            .unwrap_or_else(|| empty.clone())
    } else {
        empty.clone()
    };

    let mut out_themes = BTreeMap::new();
    let Some(themes) = themes else { return (colors, out_themes) };
    let Some(themes_object) = r.at_key("themes", |r| r.expect_object(themes, "`themes`")) else {
        return (colors, out_themes);
    };
    r.at_key("themes", |r| {
        r.check_duplicate_keys(themes_object);
        for theme in &themes_object.properties {
            let theme_name = theme.name.as_str();
            let palette = r.at_key(theme_name, |r| -> Option<Palette> {
                if theme_name.trim().is_empty() {
                    r.error(DiagnosticKind::InvalidValue, name_range(&theme.name), "theme names must not be empty");
                    return None;
                }
                let object = r.expect_object(&theme.value, "a theme")?;
                r.check_duplicate_keys(object);
                let mut overrides: BTreeMap<Box<str>, TokenDef> = BTreeMap::new();
                let mut ok = true;
                for prop in &object.properties {
                    let token = prop.name.as_str();
                    if names.binary_search_by(|n| (**n).cmp(token)).is_err() {
                        r.at_key(token, |r| {
                            let hint = match did_you_mean(token, names.iter().map(|n| &**n)) {
                                Some(best) => format!(
                                    "did you mean `{best}`? Themes can only override tokens defined in `colors`"
                                ),
                                None => "themes can only override tokens defined in `colors`; add it there first"
                                    .to_string(),
                            };
                            r.error(
                                DiagnosticKind::UnknownToken,
                                name_range(&prop.name),
                                format!("theme \"{theme_name}\" overrides `{token}`, which isn't in `colors`"),
                            )
                            .hint = Some(hint);
                        });
                        ok = false;
                        continue;
                    }
                    match r.at_key(token, |r| palette_value(r, &prop.value)) {
                        Some(def) => {
                            overrides.entry(token.into()).or_insert(def);
                        }
                        None => ok = false,
                    }
                }
                if !ok || !base_ok {
                    return None;
                }
                let mut merged: BTreeMap<Box<str>, &TokenDef> = base.iter().map(|(k, v)| (k.clone(), v)).collect();
                for (k, v) in &overrides {
                    merged.insert(k.clone(), v);
                }
                resolve(r, &names, &merged, Some(theme_name))
            });
            if let Some(palette) = palette {
                out_themes.insert(theme_name.to_string(), palette);
            }
        }
    });
    (colors, out_themes)
}

fn sanitize_token(name: &str) -> String {
    let mut out: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    if out.chars().next().is_none_or(|c| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

/// Compiles one palette value: a constant colour expression that may refer to other tokens.
fn palette_value(r: &mut Reader<'_>, value: &ast::Value<'_>) -> Option<TokenDef> {
    if !matches!(value, ast::Value::StringLit(_)) {
        r.error(
            DiagnosticKind::TypeMismatch,
            span(value),
            format!("a palette colour must be a string, found {}", describe(value)),
        )
        .hint = Some("such as \"#ff8800\", \"rgba(0, 0, 0, 0.5)\" or \"@other_token\"".into());
        return None;
    }
    let mut options = CompileOptions::new(Type::Color);
    options.reject_bare_identifier = true;
    let expression = r.expression(value, &options, EvalClass::CONSTANT, Usage::Palette)?;
    if let Some(constant) = expression.constant_value()
        && <Color as crate::property::PropertyType>::from_value(constant).is_none()
    {
        r.error(DiagnosticKind::InvalidValue, span(value), format!("{} is not a colour", constant_text(constant)));
        return None;
    }
    let mut refs = BTreeSet::new();
    expression.node().visit(&mut |node| {
        if let Node::Palette { name, .. } = node {
            refs.insert(name.clone());
        }
    });
    Some(TokenDef { expression, range: span(value), refs })
}

fn constant_text(value: &crate::Value<'_>) -> String {
    match value {
        crate::Value::String(s) => format!("'{s}'"),
        other => other.to_string(),
    }
}

/// Evaluates every token in dependency order. Reports cycles and failures; `None` if any.
fn resolve(
    r: &mut Reader<'_>,
    names: &Arc<[Box<str>]>,
    defs: &BTreeMap<Box<str>, &TokenDef>,
    theme: Option<&str>,
) -> Option<Palette> {
    let mut colors = vec![Color::TRANSPARENT; names.len()];
    let mut done = vec![false; names.len()];
    let index = |name: &str| names.binary_search_by(|n| (**n).cmp(name)).ok();
    // Kahn's algorithm: repeatedly evaluate tokens whose references are all resolved.
    let mut progress = true;
    let mut ok = true;
    while progress {
        progress = false;
        for (name, def) in defs {
            let Some(i) = index(name) else { continue };
            if done[i] || !def.refs.iter().all(|dep| index(dep).is_some_and(|j| done[j])) {
                continue;
            }
            let palette = Palette::from_parts(names.clone(), colors.clone());
            match def.expression.eval_color(&EvalContext::new(&palette)) {
                Some(color) => colors[i] = color,
                None => {
                    r.at_key(name, |r| {
                        r.error(
                            DiagnosticKind::InvalidValue,
                            def.range.clone(),
                            format!("`{name}` doesn't evaluate to a colour"),
                        );
                    });
                    ok = false;
                }
            }
            done[i] = true;
            progress = true;
        }
    }
    // Whatever is left is on, or depends on, a cycle.
    let mut reported: BTreeSet<Box<str>> = BTreeSet::new();
    for (name, def) in defs {
        let Some(i) = index(name) else { continue };
        if done[i] || reported.contains(name) {
            continue;
        }
        if let Some(cycle) = find_cycle(name, defs) {
            reported.extend(cycle.iter().cloned());
            let path: Vec<String> = cycle.iter().chain(std::iter::once(&cycle[0])).map(|n| format!("@{n}")).collect();
            let context = theme.map_or(String::new(), |t| format!(" in theme \"{t}\""));
            r.at_key(name, |r| {
                r.error(
                    DiagnosticKind::PaletteCycle,
                    def.range.clone(),
                    format!("palette tokens refer to each other in a cycle{context}: {}", path.join(" → ")),
                )
                .hint = Some("one of them needs a colour of its own".into());
            });
        }
        ok = false;
    }
    ok.then(|| Palette::from_parts(names.clone(), colors))
}

/// A cycle through `start`, following references, if there is one.
fn find_cycle(start: &str, defs: &BTreeMap<Box<str>, &TokenDef>) -> Option<Vec<Box<str>>> {
    // Walk references depth-first with an explicit stack; the path is the current chain.
    let mut path: Vec<Box<str>> = vec![start.into()];
    let mut iters: Vec<Vec<Box<str>>> = vec![defs.get(start)?.refs.iter().cloned().collect()];
    let mut visited: BTreeSet<Box<str>> = BTreeSet::new();
    while let Some(next_refs) = iters.last_mut() {
        let Some(next) = next_refs.pop() else {
            iters.pop();
            if let Some(done) = path.pop() {
                visited.insert(done);
            }
            continue;
        };
        if *next == *start {
            return Some(path);
        }
        if path.contains(&next) || visited.contains(&next) {
            continue;
        }
        let Some(def) = defs.get(&next) else { continue };
        iters.push(def.refs.iter().cloned().collect());
        path.push(next);
    }
    None
}

// ---------------------------------------------------------------------------------------------------------------
// Layers

fn parse_layers(r: &mut Reader<'_>, value: &ast::Value<'_>) -> Vec<Layer> {
    let ast::Value::Array(array) = value else {
        r.error(
            DiagnosticKind::TypeMismatch,
            span(value),
            format!("`layers` must be an array, found {}", describe(value)),
        );
        return Vec::new();
    };
    let mut layers = Vec::with_capacity(array.elements.len());
    let mut ids: BTreeMap<String, usize> = BTreeMap::new();
    for (index, element) in array.elements.iter().enumerate() {
        let layer = r.at_index(index, |r| parse_layer(r, element));
        r.layer = None;
        // Ids are checked even in layers with other errors, so one mistake doesn't hide another.
        if let Some((id, id_range)) = layer_id(element) {
            if let Some(&first_line) = ids.get(id) {
                r.at_index(index, |r| {
                    r.layer = Some(id.to_string());
                    r.at_key("id", |r| {
                        r.error(DiagnosticKind::DuplicateLayerId, id_range, format!("duplicate layer id \"{id}\""))
                            .hint = Some(format!(
                            "the first layer with this id is on line {first_line}; layer ids must be unique"
                        ));
                    });
                    r.layer = None;
                });
                continue;
            }
            ids.insert(id.to_string(), line_of(r, id_range.start));
        }
        if let Some((layer, _)) = layer {
            layers.push(layer);
        }
    }
    layers
}

/// A layer object's id and its range, if it is a non-empty string.
pub(crate) fn layer_id<'v>(element: &'v ast::Value<'_>) -> Option<(&'v str, Range<usize>)> {
    let ast::Value::Object(object) = element else { return None };
    let value = &object.get("id")?.value;
    match value {
        ast::Value::StringLit(s) if !s.value.is_empty() => Some((&s.value, span(value))),
        _ => None,
    }
}

fn line_of(r: &Reader<'_>, offset: usize) -> usize {
    r.src[..offset.min(r.src.len())].matches('\n').count() + 1
}

/// Parses one layer object. Returns the layer and the range of its id.
pub(crate) fn parse_layer(r: &mut Reader<'_>, value: &ast::Value<'_>) -> Option<(Layer, Range<usize>)> {
    let object = r.expect_object(value, "a layer")?;
    let start = object.range.start..object.range.start + 1;
    r.check_duplicate_keys(object);

    let id_value = object.get("id").map(|p| &p.value);
    let id = match id_value {
        Some(v) => r.at_key("id", |r| r.expect_nonempty_string(v, "a layer id").map(str::to_string)),
        None => {
            r.error(DiagnosticKind::MissingKey, start.clone(), "a layer needs an `id`").hint =
                Some("\"id\": \"a-unique-name\"".into());
            None
        }
    };
    r.layer.clone_from(&id);
    let type_value = object.get("type").map(|p| &p.value);
    let layer_type = match type_value {
        Some(v) => r.at_key("type", |r| parse_layer_type(r, v)),
        None => {
            r.error(DiagnosticKind::MissingKey, start.clone(), "a layer needs a `type`").hint =
                Some("one of \"background\", \"fill\", \"line\", \"symbol\", \"circle\"".into());
            None
        }
    };
    let (Some(id), Some(layer_type)) = (id, layer_type) else { return None };
    r.layer_type = Some(layer_type.as_str());
    let errors_before = r.error_count();
    let mut layer = Layer::new(id, layer_type);
    let mut ranges: BTreeMap<&'static str, Range<usize>> = BTreeMap::new();
    for prop in &object.properties {
        let key = prop.name.as_str();
        if key == "id" || key == "type" {
            continue;
        }
        let key_range = name_range(&prop.name);
        // Record every known key that is present, valid or not, so validation doesn't report it as missing.
        if let Some(canonical) = canonical_key(layer_type, key) {
            ranges.entry(canonical).or_insert_with(|| span(&prop.value));
        }
        apply_key(r, &mut layer, key, key_range, &prop.value, Some(object));
    }
    validate_layer(r, &layer, &ranges, start);
    let id_range = id_value.map_or(0..0, span);
    r.layer_type = None;
    (r.error_count() == errors_before).then_some((layer, id_range))
}

fn parse_layer_type(r: &mut Reader<'_>, value: &ast::Value<'_>) -> Option<LayerType> {
    let name = r.expect_string(value, "the layer `type`")?;
    if let Some(t) = LayerType::from_name(name) {
        return Some(t);
    }
    if LayerType::RESERVED.contains(&name) || name == "fill-extrusion" {
        r.error(DiagnosticKind::Unsupported, span(value), format!("{name} layers aren't supported yet")).hint =
            Some("this layer type is reserved for a later version of Level Style".into());
        return None;
    }
    let names = LayerType::ALL.map(LayerType::as_str);
    let hint = match did_you_mean(name, names) {
        Some(best) => format!("did you mean \"{best}\"?"),
        None => format!("use one of {}", names.map(|n| format!("\"{n}\"")).join(", ")),
    };
    r.error(DiagnosticKind::InvalidValue, span(value), format!("unknown layer type \"{name}\"")).hint = Some(hint);
    None
}

/// The result of applying one layer key.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Applied {
    Unknown,
    Invalid,
    Set {
        /// The canonical key.
        canonical: &'static str,
        /// Whether the value changed.
        changed: bool,
        /// Whether only uniforms need updating (a paint value that isn't stored per feature).
        paint_only: bool,
    },
}

/// The canonical spelling of a known layer key, if `key` is one (or a hyphenated legacy spelling of one).
fn canonical_key(layer_type: LayerType, key: &str) -> Option<&'static str> {
    let head = key.split('.').next().unwrap_or(key);
    let lookup = |k: &str| -> Option<&'static str> {
        COMMON_LAYER_KEYS.iter().copied().chain(layer_type.properties().into_iter().map(|s| s.name)).find(|n| *n == k)
    };
    lookup(head).or_else(|| lookup(&head.replace('-', "_")))
}

/// Applies one key of a layer: a common field or a type-specific property. Used by loading and runtime edits.
pub(crate) fn apply_key(
    r: &mut Reader<'_>,
    layer: &mut Layer,
    key: &str,
    key_range: Range<usize>,
    value: &ast::Value<'_>,
    object: Option<&ast::Object<'_>>,
) -> Applied {
    let layer_type = layer.layer_type();
    // Legacy spellings: `text-size`, and `visibility: "none"`.
    let owned_key;
    let key = if key.contains('-')
        && let Some(canonical) = canonical_key(layer_type, key)
    {
        let head = key.split('.').next().unwrap_or(key);
        deprecated_spelling(r, head, canonical, key_range.clone());
        if head != canonical && object.is_some_and(|o| o.get(canonical).is_some()) {
            return Applied::Set { canonical, changed: false, paint_only: true };
        }
        owned_key = key.replacen(head, canonical, 1);
        owned_key.as_str()
    } else {
        key
    };
    if key == "visibility" {
        return r.at_key("visibility", |r| {
            r.warn(DiagnosticKind::Deprecated, key_range.clone(), "`visibility` is a legacy spelling").hint =
                Some("use \"visible\": true or false".into());
            match value {
                ast::Value::StringLit(s) if s.value == "visible" || s.value == "none" => {
                    let visible = s.value == "visible";
                    let changed = layer.visible != visible;
                    layer.visible = visible;
                    Applied::Set { canonical: "visible", changed, paint_only: false }
                }
                other => {
                    r.error(DiagnosticKind::InvalidValue, span(other), "`visibility` must be \"visible\" or \"none\"");
                    Applied::Invalid
                }
            }
        });
    }
    let has_features = layer_type.has_features();
    let common = |r: &mut Reader<'_>, name: &'static str, layer: &mut Layer| -> Applied {
        if !has_features && matches!(name, "source" | "source_layer" | "filter") {
            r.at_key(name, |r| {
                r.error(
                    DiagnosticKind::SourceLayer,
                    key_range.clone(),
                    format!("background layers don't take `{name}`"),
                )
                .hint = Some("a background fills the whole map; remove this key".into());
            });
            return Applied::Invalid;
        }
        if !has_features && matches!(name, "interactive" | "accessibility") {
            r.at_key(name, |r| {
                r.warn(
                    DiagnosticKind::NoEffect,
                    key_range.clone(),
                    format!("`{name}` has no effect on background layers"),
                )
                .hint = Some("background layers have no features".into());
            });
        }
        r.at_key(name, |r| apply_common(r, layer, name, value))
    };
    match key {
        "id" | "type" => {
            r.at_key(key, |r| {
                r.error(
                    DiagnosticKind::InvalidValue,
                    key_range.clone(),
                    format!("a layer's `{key}` can't be changed"),
                )
                .hint = Some("remove the layer and add a new one".into());
            });
            Applied::Invalid
        }
        "source" => common(r, "source", layer),
        "source_layer" => common(r, "source_layer", layer),
        "filter" => common(r, "filter", layer),
        "minzoom" => common(r, "minzoom", layer),
        "maxzoom" => common(r, "maxzoom", layer),
        "visible" => common(r, "visible", layer),
        "transition" => common(r, "transition", layer),
        "interactive" => common(r, "interactive", layer),
        "accessibility" => common(r, "accessibility", layer),
        _ => match layer.kind.set(r, key, key_range.clone(), value) {
            SetOutcome::Set(assigned) => Applied::Set {
                canonical: canonical_key(layer_type, key).unwrap_or("property"),
                changed: assigned.changed,
                paint_only: assigned.kind == PropertyKind::Paint && !assigned.per_feature,
            },
            SetOutcome::Invalid => Applied::Invalid,
            SetOutcome::Unknown => {
                report_unknown_layer_key(r, layer_type, key, key_range);
                Applied::Unknown
            }
        },
    }
}

fn report_unknown_layer_key(r: &mut Reader<'_>, layer_type: LayerType, key: &str, range: Range<usize>) {
    let known: Vec<&'static str> =
        COMMON_LAYER_KEYS.iter().copied().chain(layer_type.properties().into_iter().map(|s| s.name)).collect();
    let head = key.split('.').next().unwrap_or(key);
    let elsewhere: Vec<&str> = LayerType::ALL
        .into_iter()
        .filter(|t| *t != layer_type && t.properties().iter().any(|s| s.name == head))
        .map(LayerType::as_str)
        .collect();
    let elsewhere = (!elsewhere.is_empty()).then(|| format!("{} layers", elsewhere.join(" and ")));
    let group = format!("a {layer_type} layer");
    if let Some((_, rest)) = key.split_once('.')
        && let Some(spec) = layer_type.properties().iter().find(|s| s.name == head && !s.children.is_empty())
    {
        report_unknown_nested_key(r, spec, rest, range);
        return;
    }
    if let Some(name) = level_spelling(&known, head) {
        let hint = format!("Level Style calls this `{name}`");
        report_unknown_key(r, key, range, &group, Some(hint));
        return;
    }
    unknown_key(r, key, range, &group, known.iter().copied(), elsewhere.as_deref());
}

/// Reports an unknown dotted key inside a nested group (`text_background.radiu`), naming the group it is missing
/// from and suggesting a key of that group.
fn report_unknown_nested_key(r: &mut Reader<'_>, group: &PropertySpec, rest: &str, range: Range<usize>) {
    let (part, tail) = rest.split_once('.').map_or((rest, None), |(part, tail)| (part, Some(tail)));
    if let (Some(tail), Some(child)) = (tail, group.children.iter().find(|s| s.name == part && !s.children.is_empty()))
    {
        return r.at_key(group.name, |r| report_unknown_nested_key(r, child, tail, range));
    }
    let names = group.children.iter().map(|s| s.name).collect::<Vec<_>>();
    r.at_key(group.name, |r| unknown_key(r, rest, range, &format!("`{}`", group.name), names, None));
}

/// The Level Style name of a key spelled the Mapbox/MapLibre way, such as `line-width`, `text_font` or
/// `icon-image`: those names carry the layer type as a prefix, which Level Style drops.
fn level_spelling(known: &[&'static str], key: &str) -> Option<&'static str> {
    let key = key.replace('-', "_");
    let find = |name: &str| known.iter().copied().find(|k| *k == name);
    match key.as_str() {
        "text_field" => return find("text"),
        "icon_image" => return find("icon"),
        _ => {}
    }
    ["background_", "fill_", "line_", "circle_", "symbol_", "text_", "icon_"]
        .into_iter()
        .find_map(|prefix| key.strip_prefix(prefix).and_then(find))
}

fn apply_common(r: &mut Reader<'_>, layer: &mut Layer, name: &'static str, value: &ast::Value<'_>) -> Applied {
    fn set<T: PartialEq>(slot: &mut T, new: T, name: &'static str, paint_only: bool) -> Applied {
        let changed = *slot != new;
        *slot = new;
        Applied::Set { canonical: name, changed, paint_only }
    }
    let null = matches!(value, ast::Value::NullKeyword(_));
    match name {
        "source" => {
            let Some(id) = r.expect_nonempty_string(value, "`source`") else { return Applied::Invalid };
            if !r.env.sources.contains_key(id) {
                let hint = match did_you_mean(id, r.env.sources.keys().map(String::as_str)) {
                    Some(best) => format!("did you mean \"{best}\"?"),
                    None if r.env.sources.is_empty() => "define it in the top-level `sources` object".to_string(),
                    None => format!(
                        "defined sources: {}",
                        r.env.sources.keys().map(|s| format!("\"{s}\"")).collect::<Vec<_>>().join(", ")
                    ),
                };
                r.error(DiagnosticKind::UnknownSource, span(value), format!("unknown source \"{id}\"")).hint =
                    Some(hint);
                return Applied::Invalid;
            }
            set(&mut layer.source, Some(id.to_string()), name, false)
        }
        "source_layer" => {
            if null {
                return set(&mut layer.source_layer, None, name, false);
            }
            let Some(source_layer) = r.expect_nonempty_string(value, "`source_layer`") else { return Applied::Invalid };
            set(&mut layer.source_layer, Some(source_layer.to_string()), name, false)
        }
        "filter" => match value {
            ast::Value::NullKeyword(_) | ast::Value::BooleanLit(ast::BooleanLit { value: true, .. }) => {
                set(&mut layer.filter, None, name, false)
            }
            ast::Value::BooleanLit(_) => match Expression::compile("false", Type::Bool) {
                Ok(never) => set(&mut layer.filter, Some(never), name, false),
                Err(_) => Applied::Invalid,
            },
            ast::Value::StringLit(_) | ast::Value::Array(_) => {
                match r.expression(value, &CompileOptions::new(Type::Bool), EvalClass::ZOOM_AND_FEATURE, Usage::Filter)
                {
                    Some(filter) => {
                        let filter = (filter.constant_value() != Some(&crate::Value::Bool(true))).then_some(filter);
                        set(&mut layer.filter, filter, name, false)
                    }
                    None => Applied::Invalid,
                }
            }
            other => {
                r.error(
                    DiagnosticKind::TypeMismatch,
                    span(other),
                    format!("`filter` must be an expression string, found {}", describe(other)),
                )
                .hint = Some("such as \"class == 'primary'\"".into());
                Applied::Invalid
            }
        },
        "minzoom" | "maxzoom" => {
            let default = if name == "minzoom" { 0.0 } else { 24.0 };
            let zoom = if null { Some(default) } else { r.expect_number(value, &format!("`{name}`"), 0.0, 24.0) };
            let Some(zoom) = zoom else { return Applied::Invalid };
            let slot = if name == "minzoom" { &mut layer.minzoom } else { &mut layer.maxzoom };
            set(slot, zoom, name, false)
        }
        "visible" => match if null { Some(true) } else { r.expect_bool(value, "`visible`") } {
            Some(visible) => set(&mut layer.visible, visible, name, false),
            None => Applied::Invalid,
        },
        "interactive" => match if null { Some(false) } else { r.expect_bool(value, "`interactive`") } {
            Some(interactive) => set(&mut layer.interactive, interactive, name, false),
            None => Applied::Invalid,
        },
        "transition" => {
            if null {
                return set(&mut layer.transition_ms, None, name, true);
            }
            match r.expect_integer(value, "`transition`", 0, u32::MAX) {
                Some(ms) => set(&mut layer.transition_ms, Some(ms), name, true),
                None => Applied::Invalid,
            }
        }
        _ => {
            if null {
                return set(&mut layer.accessibility, None, name, false);
            }
            match parse_accessibility(r, value) {
                Some(accessibility) => set(&mut layer.accessibility, Some(accessibility), name, false),
                None => Applied::Invalid,
            }
        }
    }
}

fn parse_accessibility(r: &mut Reader<'_>, value: &ast::Value<'_>) -> Option<Accessibility> {
    let object = r.expect_object(value, "`accessibility`")?;
    r.check_duplicate_keys(object);
    let mut label = None;
    let mut ok = true;
    for prop in &object.properties {
        match prop.name.as_str() {
            "label" => {
                label = r.at_key("label", |r| {
                    let usage_value = &prop.value;
                    if !matches!(usage_value, ast::Value::StringLit(_) | ast::Value::Array(_)) {
                        r.error(
                            DiagnosticKind::TypeMismatch,
                            span(usage_value),
                            format!("`label` must be an expression string, found {}", describe(usage_value)),
                        );
                        return None;
                    }
                    let expression = r.expression(
                        usage_value,
                        &CompileOptions::new(Type::String),
                        EvalClass::ALL,
                        Usage::Accessibility,
                    )?;
                    Some(
                        match expression
                            .constant_value()
                            .and_then(<String as crate::property::PropertyType>::from_value)
                        {
                            Some(text) => Property::from_constant(text),
                            None => Property::from_expression(expression, String::new()),
                        },
                    )
                });
                ok &= label.is_some();
            }
            other => unknown_key(r, other, name_range(&prop.name), "`accessibility`", ["label"], None),
        }
    }
    match label {
        Some(label) => Some(Accessibility { label }),
        None => {
            if ok {
                r.error(DiagnosticKind::MissingKey, span(value), "`accessibility` needs a `label` expression").hint =
                    Some("such as { \"label\": \"name\" }".into());
            }
            None
        }
    }
}

/// Checks what can only be checked once all keys are known.
pub(crate) fn validate_layer(
    r: &mut Reader<'_>,
    layer: &Layer,
    ranges: &BTreeMap<&'static str, Range<usize>>,
    fallback: Range<usize>,
) {
    let layer_type = layer.layer_type();
    let at = |key: &str| ranges.get(key).cloned().unwrap_or_else(|| fallback.clone());
    if layer_type.has_features() {
        match layer.source.as_deref().map(|id| (id, r.env.sources.get(id).copied())) {
            None => {
                if !ranges.contains_key("source") {
                    r.error(
                        DiagnosticKind::MissingKey,
                        fallback.clone(),
                        format!("{layer_type} layers need a `source`"),
                    )
                    .hint = Some("\"source\": \"<id of a source in `sources`>\"".into());
                }
            }
            Some((id, Some(SourceShape::Vector))) if layer.source_layer.is_none() => {
                r.error(
                    DiagnosticKind::SourceLayer,
                    at("source"),
                    format!("source \"{id}\" is a vector source, so the layer needs a `source_layer`"),
                )
                .hint = Some("name the tile layer to read, such as \"transportation\"".into());
            }
            Some((id, Some(SourceShape::GeoJson))) if layer.source_layer.is_some() => {
                r.at_key("source_layer", |r| {
                    r.error(
                        DiagnosticKind::SourceLayer,
                        at("source_layer"),
                        format!("source \"{id}\" is a GeoJSON source, which has a single layer"),
                    )
                    .hint = Some("remove `source_layer`".into());
                });
            }
            _ => {}
        }
    }
    if layer.minzoom >= layer.maxzoom {
        let key = if ranges.contains_key("maxzoom") { "maxzoom" } else { "minzoom" };
        r.at_key(key, |r| {
            let message = format!(
                "`maxzoom` ({}) must be greater than `minzoom` ({})",
                crate::Value::Number(layer.maxzoom),
                crate::Value::Number(layer.minzoom)
            );
            r.error(DiagnosticKind::InvalidValue, at(key), message);
        });
    }
    if let LayerKind::Symbol(symbol) = &layer.kind
        && symbol.layout.text.is_none()
        && symbol.layout.icon.is_none()
    {
        r.warn(
            DiagnosticKind::NoEffect,
            fallback,
            "this symbol layer has neither `text` nor `icon`, so it draws nothing",
        )
        .hint = Some("add \"text\": \"name\" or \"icon\": \"'marker'\"".into());
    }
}

/// Compiles the reader's whole text as a filter, for `set_filter`.
pub(crate) fn compile_filter_text(r: &mut Reader<'_>) -> Option<Expression> {
    r.expression_whole(&CompileOptions::new(Type::Bool), EvalClass::ZOOM_AND_FEATURE, Usage::Filter)
}
