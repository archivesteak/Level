//! Property tests: no input, however broken, makes the parser, the compiler or the evaluator panic; and the
//! allocation-free evaluators agree with the general one.

use std::sync::LazyLock;

use level_style::{
    Color, EvalContext, Expression, GeometryType, LayerKind, Palette, PaletteColor, PaletteUse, SimpleFeature, Style,
    Type, Value,
};
use proptest::collection::{btree_map, vec};
use proptest::prelude::*;
use proptest::sample::select;
use serde_json::{Map, json};

const REALISTIC: &str = include_str!("data/openmaptiles.jsonc");

static REALISTIC_STYLE: LazyLock<Style> = LazyLock::new(|| Style::from_jsonc(REALISTIC).unwrap());

// ---------------------------------------------------------------------------------------------------------------
// Strategies

const WORDS: &[&str] = &[
    "zoom",
    "rank",
    "class",
    "name",
    "missing",
    "flag",
    "tags",
    "color",
    "state",
    ".",
    "hover",
    "@land",
    "@water",
    "@",
    "null",
    "true",
    "false",
    "get",
    "has",
    "(",
    ")",
    "[",
    "]",
    ",",
    "=>",
    "?",
    ":",
    "??",
    "&&",
    "||",
    "!",
    "+",
    "-",
    "*",
    "/",
    "%",
    "==",
    "!=",
    "<",
    "<=",
    ">",
    ">=",
    "in",
    "not",
    "'a'",
    "\"b\"",
    "'",
    "\"",
    "\\",
    "1",
    "0",
    "-1",
    "1e308",
    "0.5",
    ".5",
    "1e",
    "#fff",
    "#ff000080",
    "#12",
    "_",
    "match",
    "step",
    "interpolate",
    "linear",
    "exp",
    "bezier",
    "coalesce",
    "rgb",
    "rgba",
    "hsl",
    "hsla",
    "mix",
    "alpha",
    "to_number",
    "to_string",
    "localized_name",
    "feature_id",
    "geometry_type",
    "length",
    "upper",
    "lower",
    "concat",
    "min",
    "max",
    "pow",
    "sqrt",
    "ln",
    "log2",
    "abs",
    "round",
    "floor",
    "ceil",
    "clamp",
    "50%",
    "%",
    " ",
    "é",
    "\u{0}",
    "𝄞",
];

/// Token soup: mostly invalid, sometimes valid expressions.
fn soup() -> impl Strategy<Value = String> {
    vec(select(WORDS), 0..24).prop_map(|words| words.join(" "))
}

fn leaf() -> impl Strategy<Value = String> {
    prop_oneof![
        (-100i32..100).prop_map(|n| n.to_string()),
        any::<f64>().prop_map(|n| format!("{n:?}")),
        select(vec![
            "zoom",
            "rank",
            "class",
            "name",
            "missing",
            "flag",
            "tags",
            "color",
            "state.hover",
            "state('count')",
            "@land",
            "@water",
            "null",
            "true",
            "false",
            "'primary'",
            "'#ff0000'",
            "''",
            "'1e3'",
            "#abc",
            "#11223344",
            "localized_name()",
            "feature_id()",
            "geometry_type()",
            "[1, 2]",
            "[]",
            "['a', 1]",
            "get('name:en')",
            "has('rank')",
        ])
        .prop_map(String::from),
    ]
}

/// Grammar-shaped expressions, nested up to 6 levels; many are ill-typed, many are fine.
fn expression() -> impl Strategy<Value = String> {
    const BINARY: &[&str] = &["+", "-", "*", "/", "%", "==", "!=", "<", "<=", ">", ">=", "&&", "||", "??"];
    const UNARY_FNS: &[&str] = &[
        "abs",
        "round",
        "floor",
        "ceil",
        "sqrt",
        "ln",
        "log2",
        "upper",
        "lower",
        "to_number",
        "to_string",
        "length",
        "min",
        "max",
        "concat",
        "coalesce",
    ];
    const BINARY_FNS: &[&str] = &["pow", "min", "max", "alpha", "concat", "coalesce", "get", "has", "state"];
    const CURVES: &[&str] =
        &["linear", "exp(2)", "exp(0.5)", "exp(1)", "bezier(0.42, 0, 0.58, 1)", "bezier(0, 2, 1, -1)"];
    leaf().prop_recursive(6, 96, 5, |inner| {
        prop_oneof![
            (inner.clone(), select(BINARY), inner.clone()).prop_map(|(a, op, b)| format!("({a} {op} {b})")),
            (select(&["!", "-"][..]), inner.clone()).prop_map(|(op, a)| format!("{op}({a})")),
            (inner.clone(), inner.clone(), inner.clone()).prop_map(|(c, a, b)| format!("({c} ? {a} : {b})")),
            (select(UNARY_FNS), inner.clone()).prop_map(|(f, a)| format!("{f}({a})")),
            (select(BINARY_FNS), inner.clone(), inner.clone()).prop_map(|(f, a, b)| format!("{f}({a}, {b})")),
            (inner.clone(), inner.clone(), inner.clone()).prop_map(|(a, b, c)| format!("clamp({a}, {b}, {c})")),
            (inner.clone(), inner.clone(), inner.clone()).prop_map(|(a, b, c)| format!("mix({a}, {b}, {c})")),
            (inner.clone(), inner.clone(), inner.clone()).prop_map(|(a, b, c)| format!("rgb({a}, {b}, {c})")),
            vec(inner.clone(), 0..4).prop_map(|items| format!("[{}]", items.join(", "))),
            (inner.clone(), vec(leaf(), 0..6), any::<bool>()).prop_map(|(a, list, not)| format!(
                "({a} {}in [{}])",
                if not { "not " } else { "" },
                list.join(", ")
            )),
            (inner.clone(), vec((leaf(), inner.clone()), 0..4), inner.clone()).prop_map(|(input, arms, default)| {
                let arms: Vec<String> = arms.into_iter().map(|(label, value)| format!("{label} => {value}")).collect();
                format!("match({input}, {}{}_ => {default})", arms.join(", "), if arms.is_empty() { "" } else { ", " })
            }),
            (select(CURVES), inner.clone(), vec((-5i32..30, inner.clone()), 1..4)).prop_map(|(curve, input, stops)| {
                let stops: Vec<String> = stops.into_iter().map(|(at, value)| format!("{at} => {value}")).collect();
                format!("interpolate({curve}, {input}, {})", stops.join(", "))
            }),
            (inner.clone(), inner.clone(), vec((-5i32..30, inner), 0..3)).prop_map(|(input, first, stops)| {
                let stops: String = stops.into_iter().map(|(at, value)| format!(", {at} => {value}")).collect();
                format!("step({input}, {first}{stops})")
            }),
        ]
    })
}

fn expected_type() -> impl Strategy<Value = Type> {
    select(vec![
        Type::Value,
        Type::Number,
        Type::String,
        Type::Bool,
        Type::Color,
        Type::number_array(Some(2)),
        Type::number_array(None),
    ])
}

fn value() -> impl Strategy<Value = Value<'static>> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<f64>().prop_map(Value::Number),
        (-10i32..10).prop_map(|n| Value::Number(f64::from(n))),
        "[a-z#0-9 :é]{0,8}".prop_map(|s| Value::String(s.into())),
        select(vec!["primary", "#ff0000", "rgb(1, 2, 3)", "red", "1e3", " 42 ", "", "name"])
            .prop_map(|s| Value::String(s.into())),
        (0.0f32..=1.0, 0.0f32..=1.0, 0.0f32..=1.0, 0.0f32..=1.0)
            .prop_map(|(r, g, b, a)| Value::Color(Color::new(r, g, b, a))),
    ];
    leaf.prop_recursive(2, 8, 4, |inner| vec(inner, 0..4).prop_map(Value::Array))
}

/// A feature with random values for the keys the expressions read.
fn feature() -> impl Strategy<Value = SimpleFeature> {
    const KEYS: &[&str] = &["rank", "class", "name", "name:en", "name:de", "flag", "tags", "color", "count"];
    (
        select(vec![GeometryType::Point, GeometryType::Line, GeometryType::Polygon]),
        value(),
        vec((select(KEYS), value()), 0..8),
    )
        .prop_map(|(geometry, id, properties)| {
            let mut feature = SimpleFeature::new(geometry).with_id(id);
            for (key, value) in properties {
                feature = feature.with(key, value);
            }
            feature
        })
}

fn zoom() -> impl Strategy<Value = f64> {
    prop_oneof![0.0..24.0, any::<f64>()]
}

fn json() -> impl Strategy<Value = serde_json::Value> {
    let leaf = prop_oneof![
        Just(serde_json::Value::Null),
        any::<bool>().prop_map(serde_json::Value::Bool),
        any::<f64>().prop_map(|n| json!(n)),
        any::<i64>().prop_map(|n| json!(n)),
        ".{0,10}".prop_map(serde_json::Value::String),
        select(vec![
            "line",
            "fill",
            "symbol",
            "circle",
            "background",
            "heatmap",
            "vector",
            "geojson",
            "pmtiles",
            "@land",
            "zoom",
            "name",
            "#fff",
            "tiles",
            "https://x/{z}/{x}/{y}.pbf",
            "regular",
            "round",
            "sum",
            "point",
        ])
        .prop_map(|s| json!(s)),
        expression().prop_map(serde_json::Value::String),
    ];
    leaf.prop_recursive(4, 48, 6, |inner| {
        prop_oneof![
            vec(inner.clone(), 0..6).prop_map(serde_json::Value::Array),
            btree_map(key(), inner, 0..6).prop_map(|m| serde_json::Value::Object(m.into_iter().collect())),
        ]
    })
}

fn key() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => select(KEYS).prop_map(String::from),
        1 => "[a-z_.-]{0,8}",
    ]
}

const KEYS: &[&str] = &[
    "version",
    "name",
    "metadata",
    "sources",
    "fonts",
    "colors",
    "themes",
    "transition",
    "layers",
    "type",
    "tilejson",
    "url",
    "tiles",
    "minzoom",
    "maxzoom",
    "bounds",
    "attribution",
    "data",
    "cluster",
    "cluster_radius",
    "cluster_max_zoom",
    "cluster_properties",
    "op",
    "value",
    "promote_id",
    "max_zoom",
    "tolerance",
    "buffer",
    "id",
    "source",
    "source_layer",
    "filter",
    "visible",
    "visibility",
    "interactive",
    "accessibility",
    "label",
    "color",
    "opacity",
    "width",
    "offset",
    "blur",
    "dasharray",
    "cap",
    "join",
    "miter_limit",
    "outline_color",
    "outline_width",
    "antialias",
    "placement",
    "spacing",
    "text",
    "font",
    "text_size",
    "text_anchor",
    "text_variable_anchors",
    "text_offset",
    "text_background",
    "text_background.radius",
    "shadow",
    "padding",
    "radius",
    "stroke_width",
    "halo_color",
    "icon",
    "icon_size",
    "sort_key",
    "text-size",
    "source-layer",
];

/// Layer keys, valid for some layer type or not quite.
const LAYER_KEYS: &[&str] = &[
    "source_layer",
    "filter",
    "minzoom",
    "maxzoom",
    "visible",
    "visibility",
    "interactive",
    "accessibility",
    "accessibility.label",
    "transition",
    "color",
    "opacity",
    "width",
    "offset",
    "blur",
    "dasharray",
    "cap",
    "join",
    "miter_limit",
    "outline_color",
    "outline_width",
    "antialias",
    "placement",
    "spacing",
    "max_angle",
    "allow_overlap",
    "text",
    "font",
    "text_size",
    "text_anchor",
    "text_variable_anchors",
    "text_offset",
    "text_transform",
    "text_background",
    "text_background.radius",
    "text_background.padding",
    "text_background.shadow.blur",
    "shadow",
    "shadow.color",
    "padding",
    "radius",
    "stroke_width",
    "halo_color",
    "icon",
    "icon_size",
    "sort_key",
    "text-size",
    "source-layer",
    "widht",
];

/// A value for a layer property: mostly plausible values, some random expressions, a little junk.
fn property_value() -> impl Strategy<Value = serde_json::Value> {
    prop_oneof![
        3 => (0.0f64..1.0).prop_map(|n| json!(n)),
        2 => (1.0f64..30.0).prop_map(|n| json!(n.round())),
        3 => select(vec![
            "zoom", "rank", "get('rank') ?? 1", "interpolate(linear, zoom, 5 => 1, 15 => 4)",
            "interpolate(exp(1.5), zoom, 5 => #ff0000, 15 => @land)", "step(zoom, 1, 10 => 2)",
            "state.hover ? 1 : 0.5", "class == 'primary'", "localized_name()", "name", "'label'",
            "match(class, 'primary' => 3, _ => 1)", "@water", "#ff000080", "round", "line", "center",
        ]).prop_map(|s| json!(s)),
        3 => expression().prop_map(serde_json::Value::String),
        1 => vec(0.0f64..10.0, 1..4).prop_map(|v| json!(v)),
        1 => select(vec!["regular", "butt", "point", "bevel", "#ff0000"]).prop_map(|s| json!(s)),
        1 => json(),
    ]
}

/// A style-shaped document: valid sources, fonts and palette, and layers with random properties.
fn style_document() -> impl Strategy<Value = String> {
    let layer = (
        prop_oneof![9 => Just(None), 1 => Just(Some("dup"))],
        prop_oneof![
            8 => select(vec!["background", "fill", "line", "symbol", "circle"]),
            1 => select(vec!["raster", "heatmap", "lines"]),
        ],
        prop_oneof![
            8 => select(vec![(Some("tiles"), Some("roads")), (Some("points"), None)]),
            1 => select(vec![(Some("nope"), None), (None, None), (Some("points"), Some("x")), (Some("tiles"), None)]),
        ],
        btree_map(select(LAYER_KEYS), property_value(), 0..4),
    )
        .prop_map(|(id, layer_type, (source, source_layer), properties)| {
            let mut layer = Map::new();
            if let Some(id) = id {
                layer.insert("id".into(), json!(id));
            }
            layer.insert("type".into(), json!(layer_type));
            if layer_type != "background" {
                if let Some(source) = source {
                    layer.insert("source".into(), json!(source));
                }
                if let Some(source_layer) = source_layer {
                    layer.insert("source_layer".into(), json!(source_layer));
                }
            }
            for (key, value) in properties {
                layer.insert(key.into(), value);
            }
            layer
        });
    let layers = vec(layer, 0..6).prop_map(|layers| {
        let layers = layers.into_iter().enumerate().map(|(i, mut layer)| {
            layer.entry("id").or_insert_with(|| json!(format!("layer{i}")));
            serde_json::Value::Object(layer)
        });
        layers.collect::<Vec<_>>()
    });
    let colors = btree_map(
        select(vec!["land", "ink", "text"]),
        prop_oneof![
            4 => select(vec!["#fff", "#123456", "@water", "@ink", "mix(@water, #000, 0.5)", "rgb(1, 2, 3)"]).prop_map(String::from),
            1 => select(vec!["nope", "@text"]).prop_map(String::from),
            1 => expression(),
        ],
        0..3,
    )
    .prop_map(|mut colors| {
        colors.entry("land").or_insert_with(|| "#f8f4f0".into());
        colors.insert("water", "#a0c8f0".into());
        colors
    });
    (
        layers,
        colors,
        proptest::option::of(btree_map(
            select(vec!["land", "water", "sky"]),
            select(vec!["#000", "@water", "x"]),
            0..3,
        )),
    )
        .prop_map(|(layers, colors, theme)| {
            let mut document = json!({
                "version": 1,
                "sources": {
                    "tiles": { "type": "vector", "tiles": ["https://example.com/{z}/{x}/{y}.pbf"] },
                    "points": { "type": "geojson", "data": "points.json", "cluster": true,
                                "cluster_properties": { "total": { "op": "sum", "value": "rank" } } }
                },
                "fonts": { "regular": ["Noto Sans Regular"] },
                "colors": colors,
                "layers": layers,
            });
            if let Some(theme) = theme {
                document["themes"] = json!({ "dark": theme });
            }
            serde_json::to_string_pretty(&document).unwrap()
        })
}

// ---------------------------------------------------------------------------------------------------------------
// Helpers

fn palette() -> Palette {
    [("land", Color::WHITE), ("water", Color::new(0.0, 0.0, 1.0, 1.0))].into_iter().collect()
}

/// Evaluates `expression` every way there is, checking that the specialised evaluators agree with `eval`.
fn evaluate_all_ways(expression: &Expression, cx: &EvalContext<'_>) -> Result<(), TestCaseError> {
    let value = expression.eval(cx);
    let number = expression.eval_number(cx);
    let expected_number = match &value {
        Some(Value::Number(n)) if n.is_finite() => Some(*n),
        _ => None,
    };
    prop_assert_eq!(number.map(f64::to_bits), expected_number.map(f64::to_bits), "eval_number vs eval: {:?}", value);
    let expected_bool = match &value {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::Null) => Some(false),
        _ => None,
    };
    prop_assert_eq!(expression.eval_bool(cx), expected_bool, "eval_bool vs eval: {:?}", value);
    let expected_color = match &value {
        Some(Value::Color(c)) => Some(*c),
        Some(Value::String(s)) => Color::parse(s).ok(),
        _ => None,
    };
    prop_assert_eq!(expression.eval_color(cx), expected_color, "eval_color vs eval: {:?}", value);
    // Palette tokens kept as tokens resolve to what eval_color gives; with no palette use, nothing is a token.
    let palette_color = expression.eval_palette_color(cx);
    prop_assert_eq!(palette_color.map(|c| c.resolve(cx.palette)), expected_color, "eval_palette_color vs eval");
    if expression.palette_use() == PaletteUse::None {
        prop_assert!(!matches!(palette_color, Some(PaletteColor::Token(_))), "a token without palette use");
    }
    let _ = expression.eval_str(cx);
    let _ = expression.zoom_stops(0.0, 24.0);
    let _ = expression.zoom_stops(cx.zoom, cx.zoom);
    expression.for_each_property_key(|_| {});
    if let Some(value) = &value {
        let _ = value.to_string();
    }
    Ok(())
}

/// Uses every layer of a loaded style for a feature, as a renderer would.
fn use_style(style: &Style, feature: &SimpleFeature, zoom: f64) {
    for theme in [None, Some("dark"), Some("nope")] {
        let _ = style.palette(theme);
    }
    let palette = style.palette(None);
    let cx = EvalContext::new(&palette).with_zoom(zoom).with_feature(feature).with_language("de");
    for layer in style.layers() {
        let _ = layer.is_visible_at(zoom);
        let _ = layer.matches(&cx);
        let _ = layer.feature_keys();
        let _ = style.layer_transition_ms(layer);
        layer.for_each_expression(|e| {
            let _ = e.eval(&cx);
            let _ = e.zoom_stops(0.0, 24.0);
        });
        match &layer.kind {
            LayerKind::Line(line) => {
                let _ = (
                    line.paint.width.eval(&cx),
                    line.paint.color.eval(&cx),
                    line.paint.dasharray.as_ref().map(|d| d.eval(&cx)),
                );
            }
            LayerKind::Symbol(symbol) => {
                let _ = (symbol.layout.text.as_ref().map(|t| t.eval(&cx)), symbol.layout.text_size.eval(&cx));
                let _ = style.font_stack(symbol.layout.font.as_deref());
            }
            LayerKind::Circle(circle) => {
                let _ = (circle.paint.radius.eval(&cx), circle.paint.color.eval(&cx));
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Properties

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    #[test]
    fn arbitrary_text_as_an_expression(source in ".{0,40}", expected in expected_type()) {
        if let Err(error) = Expression::compile(&source, expected) {
            let _ = error.to_string();
        }
    }

    #[test]
    fn token_soup_as_an_expression(source in soup(), expected in expected_type(), feature in feature(), zoom in zoom()) {
        let palette = palette();
        match Expression::compile(&source, expected) {
            Ok(expression) => {
                let cx = EvalContext::new(&palette).with_zoom(zoom).with_feature(&feature);
                evaluate_all_ways(&expression, &cx)?;
            }
            Err(error) => {
                let _ = error.to_string();
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn grammar_shaped_expressions(
        source in expression(),
        expected in expected_type(),
        feature in feature(),
        zoom in zoom(),
        hover in proptest::option::of(value()),
        language in proptest::option::of(select(vec!["de", "en", "pt-BR", "", "x-very-long-language-tag-indeed"])),
    ) {
        let palette = palette();
        let state: std::collections::HashMap<String, Value<'static>> =
            hover.into_iter().map(|v| ("hover".to_string(), v)).collect();
        match Expression::compile(&source, expected) {
            Ok(expression) => {
                let mut cx = EvalContext::new(&palette).with_zoom(zoom).with_feature(&feature).with_state(&state);
                if let Some(language) = language {
                    cx = cx.with_language(language);
                }
                evaluate_all_ways(&expression, &cx)?;
                // No feature, no state, no palette: still no panic.
                evaluate_all_ways(&expression, &EvalContext::default())?;
                // A constant is what evaluating gives.
                if let Some(constant) = expression.constant_value() {
                    prop_assert_eq!(Some(constant.clone()), expression.eval(&EvalContext::default()).map(Value::into_owned));
                }
            }
            Err(error) => {
                let _ = error.to_string();
            }
        }
        let _ = REALISTIC_STYLE.compile_expression(&source, expected);
    }

    #[test]
    fn arbitrary_text_as_a_style(text in ".{0,200}") {
        if let Err(error) = Style::from_jsonc(&text) {
            let _ = error.to_string();
        }
        let _ = level_style::deserialize_with_mirror(&text);
    }

    #[test]
    fn random_json_as_a_style(document in json(), versioned in any::<bool>()) {
        let mut document = document;
        if versioned && let Some(object) = document.as_object_mut() {
            object.insert("version".into(), json!(1));
        }
        let text = document.to_string();
        match Style::from_jsonc(&text) {
            Ok(style) => use_style(&style, &SimpleFeature::new(GeometryType::Point), 10.0),
            Err(error) => {
                let _ = error.to_string();
            }
        }
        let _ = level_style::deserialize_with_mirror(&text);
    }

    #[test]
    fn style_shaped_documents(text in style_document(), feature in feature(), zoom in zoom()) {
        match Style::from_jsonc(&text) {
            Ok(style) => {
                use_style(&style, &feature, zoom);
                for warning in style.warnings() {
                    let _ = warning.render(&text);
                }
            }
            Err(error) => {
                let _ = error.to_string();
                for d in error.diagnostics() {
                    prop_assert!(d.line >= 1 && d.column >= 1);
                    prop_assert!(d.span.end <= text.len());
                }
            }
        }
    }

    #[test]
    fn damaged_realistic_style(position in 0usize..REALISTIC.len(), length in 0usize..40, insert in ".{0,4}") {
        // Cut `length` bytes at `position` (on char boundaries) and insert a few random characters.
        let start = (0..=position).rev().find(|&i| REALISTIC.is_char_boundary(i)).unwrap_or(0);
        let end = (start + length..=REALISTIC.len()).find(|&i| REALISTIC.is_char_boundary(i)).unwrap_or(REALISTIC.len());
        let text = format!("{}{insert}{}", &REALISTIC[..start], &REALISTIC[end..]);
        match Style::from_jsonc(&text) {
            Ok(style) => use_style(&style, &SimpleFeature::new(GeometryType::Line).with("class", "primary"), 14.0),
            Err(error) => {
                let _ = error.to_string();
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn random_edits(
        edits in vec(
            (
                0u8..7,
                select(vec!["road-primary", "water", "place-city", "background", "incidents", "road-label", "nope"]),
                prop_oneof![9 => select(LAYER_KEYS), 1 => select(vec!["id", "type", "source", ""])],
                property_value(),
                expression(),
                select(vec!["openmaptiles", "contours", "incidents", "route", "nope", "new", ""]),
            ),
            1..6,
        ),
        feature in feature(),
    ) {
        let mut style = REALISTIC_STYLE.clone();
        for (op, layer, key, value, text, source) in edits {
            let result = match op {
                0 | 1 => style.set_layer_property(layer, key, value.clone()),
                2 => style.set_filter(layer, &text),
                3 => {
                    let json = json!({ "id": "added", "type": "line", "source": source, key: value });
                    style.add_layer_json(&json.to_string(), Some(layer))
                }
                4 => style.remove_layer(layer),
                5 => style.add_source_json(source, &value.to_string()),
                _ => style.remove_source(source),
            };
            if let Err(error) = result {
                let _ = error.to_string();
            }
        }
        use_style(&style, &feature, 12.0);
    }
}

/// Guards the generators: enough of their output must be valid for the properties above to exercise evaluation,
/// not just error reporting.
#[test]
fn generators_produce_valid_input() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let sample = |runner: &mut TestRunner, strategy: &BoxedStrategy<String>, valid: &dyn Fn(&str) -> bool| {
        let valid = (0..400).filter(|_| valid(&strategy.new_tree(runner).unwrap().current())).count();
        valid as f64 / 400.0
    };
    let expressions = sample(&mut runner, &expression().boxed(), &|s| Expression::compile(s, Type::Value).is_ok());
    let styles = sample(&mut runner, &style_document().boxed(), &|s| Style::from_jsonc(s).is_ok());
    println!("valid: {:.0}% of expressions, {:.0}% of styles", expressions * 100.0, styles * 100.0);
    assert!(expressions > 0.1, "only {expressions} of generated expressions compile");
    assert!(styles > 0.1, "only {styles} of generated styles load");
}
