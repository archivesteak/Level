//! The checked-in JSON Schema matches the model, and agrees with the parser about keys.
//!
//! To update `styles/level-style.schema.json` after changing the model, run
//! `LEVEL_BLESS=1 cargo test -p level-style --test schema`.

use std::collections::BTreeSet;

use level_style::{LayerType, PropertySpec, json_schema, json_schema_string};
use serde_json::Value;

const SCHEMA_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../styles/level-style.schema.json");

#[test]
fn checked_in_schema_is_up_to_date() {
    let generated = json_schema_string();
    if std::env::var_os("LEVEL_BLESS").is_some() {
        std::fs::create_dir_all(concat!(env!("CARGO_MANIFEST_DIR"), "/../../styles")).unwrap();
        std::fs::write(SCHEMA_PATH, &generated).unwrap();
        return;
    }
    let on_disk = std::fs::read_to_string(SCHEMA_PATH).unwrap_or_else(|_| {
        panic!("{SCHEMA_PATH} is missing; run LEVEL_BLESS=1 cargo test -p level-style --test schema")
    });
    let on_disk: Value = serde_json::from_str(&on_disk).expect("the checked-in schema is valid JSON");
    let generated: Value = serde_json::from_str(&generated).unwrap();
    assert!(
        on_disk == generated,
        "styles/level-style.schema.json is out of date; run LEVEL_BLESS=1 cargo test -p level-style --test schema"
    );
}

fn definition<'a>(schema: &'a Value, name: &str) -> &'a Value {
    &schema["definitions"][name]
}

fn property_names(definition: &Value) -> BTreeSet<String> {
    definition["properties"].as_object().map(|p| p.keys().cloned().collect()).unwrap_or_default()
}

fn layer_definition(layer_type: LayerType) -> &'static str {
    match layer_type {
        LayerType::Background => "BackgroundLayer",
        LayerType::Fill => "FillLayer",
        LayerType::Line => "LineLayer",
        LayerType::Symbol => "SymbolLayer",
        LayerType::Circle => "CircleLayer",
    }
}

#[test]
fn layer_keys_match_the_parser() {
    let schema = json_schema();
    for layer_type in LayerType::ALL {
        let def = definition(&schema, layer_definition(layer_type));
        assert_eq!(def["additionalProperties"], Value::Bool(false), "{layer_type}: unknown keys must be flagged");
        let in_schema = property_names(def);
        let mut expected: BTreeSet<String> = layer_type.properties().iter().map(|s| s.name.to_string()).collect();
        expected.extend(["id", "type", "minzoom", "maxzoom", "visible", "transition"].map(String::from));
        if layer_type.has_features() {
            expected.extend(["source", "source_layer", "filter", "interactive", "accessibility"].map(String::from));
        }
        assert_eq!(in_schema, expected, "{layer_type}: schema keys differ from the parser's");
        let required: BTreeSet<&str> =
            def["required"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        let mut expected_required = BTreeSet::from(["id", "type"]);
        if layer_type.has_features() {
            expected_required.insert("source");
        }
        assert_eq!(required, expected_required, "{layer_type}: required keys");
        assert_eq!(def["properties"]["type"]["const"], Value::from(layer_type.as_str()));
    }
}

#[test]
fn properties_carry_descriptions_defaults_and_ranges() {
    let schema = json_schema();
    let check = |def: &Value, spec: &PropertySpec, at: &str| {
        let property = &def["properties"][spec.name];
        assert!(property["description"].as_str().is_some_and(|d| !d.is_empty()), "{at}: no description");
        assert_eq!(property["description"], property["markdownDescription"], "{at}: markdownDescription");
        if spec.default != "null" {
            let default: Value = serde_json::from_str(spec.default).unwrap();
            assert_eq!(property["default"], default, "{at}: default");
        }
        if spec.min.is_finite() {
            assert_eq!(property["minimum"].as_f64(), Some(spec.min), "{at}: minimum");
        }
        if spec.max.is_finite() {
            assert_eq!(property["maximum"].as_f64(), Some(spec.max), "{at}: maximum");
        }
    };
    for layer_type in LayerType::ALL {
        let def = definition(&schema, layer_definition(layer_type));
        for spec in layer_type.properties() {
            check(def, spec, &format!("{layer_type}.{}", spec.name));
            if !spec.children.is_empty() {
                let nested = if spec.name == "text_background" { "TextBackground" } else { "Shadow" };
                for child in spec.children {
                    check(definition(&schema, nested), child, &format!("{nested}.{}", child.name));
                }
            }
        }
    }
}

#[test]
fn keywords_are_enumerated() {
    let schema = json_schema();
    let text = schema.to_string();
    for keyword in ["butt", "miter", "line_center", "top_left", "uppercase", "viewport"] {
        assert!(text.contains(&format!("\"{keyword}\"")), "keyword {keyword} missing from the schema");
    }
    // Keyword properties that take expressions accept either.
    let anchor = &definition(&schema, "SymbolLayout")["properties"]["text_anchor"];
    let anchor =
        if anchor.is_null() { &definition(&schema, "SymbolLayer")["properties"]["text_anchor"] } else { anchor };
    assert_eq!(anchor["anyOf"].as_array().map(Vec::len), Some(2), "{anchor}");
}

#[test]
fn top_level_and_sources() {
    let schema = json_schema();
    assert_eq!(schema["$schema"], "http://json-schema.org/draft-07/schema#");
    assert_eq!(schema["additionalProperties"], Value::Bool(false));
    let keys = property_names(&schema);
    let expected: BTreeSet<String> =
        ["$schema", "version", "name", "metadata", "sources", "fonts", "colors", "themes", "transition", "layers"]
            .map(String::from)
            .into();
    assert_eq!(keys, expected);
    let vector = property_names(definition(&schema, "VectorSource"));
    assert_eq!(
        vector,
        ["type", "tilejson", "tiles", "minzoom", "maxzoom", "bounds", "attribution"].map(String::from).into()
    );
    let geojson = property_names(definition(&schema, "GeoJsonSource"));
    assert_eq!(
        geojson,
        [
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
            "attribution"
        ]
        .map(String::from)
        .into()
    );
}

#[test]
fn the_realistic_style_deserializes_with_the_mirror_types() {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/openmaptiles.jsonc")).unwrap();
    level_style::deserialize_with_mirror(&text).unwrap();
}
