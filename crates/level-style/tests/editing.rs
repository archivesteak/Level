//! Runtime editing: every edit call, the change it reports, and the style it leaves behind (unchanged on failure).

use level_style::{
    Color, DiagnosticKind, EvalContext, GeometryType, LayerKind, Palette, Rebuild, SimpleFeature, Style, StyleChange,
};
use serde_json::json;

const BASE: &str = r##"{
  "version": 1,
  "sources": {
    "tiles": { "type": "vector", "tiles": ["https://example.com/{z}/{x}/{y}.pbf"] },
    "points": { "type": "geojson", "data": "points.json" },
    "unused": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } }
  },
  "fonts": { "regular": ["Noto Sans Regular"] },
  "colors": { "land": "#f8f4f0", "water": "#a0c8f0" },
  "layers": [
    { "id": "bg", "type": "background", "color": "@land" },
    { "id": "water", "type": "fill", "source": "tiles", "source_layer": "water", "color": "@water" },
    { "id": "roads", "type": "line", "source": "tiles", "source_layer": "transportation",
      "filter": "class != 'path'", "width": 2, "color": "#ffffff" },
    { "id": "labels", "type": "symbol", "source": "points", "text": "name", "font": "regular" }
  ]
}"##;

fn base() -> Style {
    let style = Style::from_jsonc(BASE).unwrap();
    assert!(style.warnings().is_empty(), "{:?}", style.warnings());
    style
}

fn ids(style: &Style) -> Vec<&str> {
    style.layers().iter().map(|l| l.id.as_str()).collect()
}

fn paint(layer: &str) -> StyleChange {
    StyleChange::Paint { layer: layer.into() }
}

fn layout(layer: &str) -> StyleChange {
    StyleChange::Layout { layer: layer.into() }
}

/// Applies `edit` to a copy of `style`, checks that it failed with `kind` and left the copy unchanged, and returns
/// the rendered error.
#[track_caller]
fn fails<T: std::fmt::Debug>(
    style: &Style,
    edit: impl FnOnce(&mut Style) -> Result<T, level_style::StyleError>,
    kind: DiagnosticKind,
) -> String {
    let mut copy = style.clone();
    let error = edit(&mut copy).expect_err("the edit should fail");
    assert!(
        error.errors().any(|d| d.kind == kind),
        "expected {kind}, got:
{error}"
    );
    assert_eq!(format!("{:?}", copy.layers()), format!("{:?}", style.layers()), "a failed edit changes no layer");
    assert_eq!(format!("{:?}", copy.sources()), format!("{:?}", style.sources()), "a failed edit changes no source");
    assert_eq!(copy.warnings().len(), style.warnings().len(), "a failed edit adds no warnings");
    error.to_string()
}

#[test]
fn add_layer() {
    let mut style = base();
    let change = style.add_layer_json(r#"{ "id": "pois", "type": "circle", "source": "points", "radius": 4 }"#, None);
    assert_eq!(change.unwrap(), StyleChange::LayerAdded { layer: "pois".into(), index: 4 });
    let change = style.add_layer_json(
        r#"// JSONC is fine here too
        { "id": "casing", "type": "line", "source": "tiles", "source_layer": "transportation", "width": 4, }"#,
        Some("roads"),
    );
    assert_eq!(change.unwrap(), StyleChange::LayerAdded { layer: "casing".into(), index: 2 });
    assert_eq!(ids(&style), ["bg", "water", "casing", "roads", "labels", "pois"]);
    assert_eq!(style.layer_index("roads"), Some(3));
    assert_eq!(StyleChange::LayerAdded { layer: "x".into(), index: 0 }.rebuild(), Rebuild::Layout);
}

#[test]
fn add_layer_errors() {
    let style = base();
    let text = fails(
        &style,
        |s| s.add_layer_json(r#"{ "id": "x", "type": "line", "source": "points" }"#, Some("nope")),
        DiagnosticKind::UnknownLayer,
    );
    assert!(text.contains("there is no layer \"nope\""), "{text}");

    let text = fails(
        &style,
        |s| s.add_layer_json(r#"{ "id": "roads", "type": "line", "source": "points", "width": "2 +" }"#, None),
        DiagnosticKind::DuplicateLayerId,
    );
    assert!(text.contains("there is already a layer \"roads\""), "{text}");
    assert!(text.contains("error[expression-syntax]"), "every problem is reported at once:\n{text}");
    assert!(text.contains(" --> 1:9 at layers[4].id"), "positions are in the added JSON:\n{text}");

    fails(
        &style,
        |s| s.add_layer_json(r#"{ "id": "x", "type": "line", "source": "tiles" }"#, None),
        DiagnosticKind::SourceLayer,
    );
    fails(
        &style,
        |s| s.add_layer_json(r#"{ "id": "x", "type": "line", "source": "points", "color": "@nope" }"#, None),
        DiagnosticKind::UnknownToken,
    );
    fails(
        &style,
        |s| {
            s.add_layer_json(
                r#"{ "id": "x", "type": "symbol", "source": "points", "text": "name", "font": "bold" }"#,
                None,
            )
        },
        DiagnosticKind::UnknownFont,
    );
    fails(&style, |s| s.add_layer_json("{ \"id\": \"x\", ", None), DiagnosticKind::JsonSyntax);
    fails(&style, |s| s.add_layer_json("", None), DiagnosticKind::JsonSyntax);
    fails(&style, |s| s.add_layer_json("[1]", None), DiagnosticKind::TypeMismatch);
}

#[test]
fn add_layer_keeps_warnings() {
    let mut style = base();
    let change =
        style.add_layer_json(r#"{ "id": "x", "type": "line", "source": "points", "widht": 3 }"#, None).unwrap();
    assert_eq!(change, StyleChange::LayerAdded { layer: "x".into(), index: 4 });
    let [warning] = style.warnings() else { panic!("{:?}", style.warnings()) };
    assert_eq!(warning.kind, DiagnosticKind::UnknownKey);
    assert_eq!(warning.path, "layers[4].widht");
    style.clear_warnings();
    assert!(style.warnings().is_empty());
}

#[test]
fn remove_layer() {
    let mut style = base();
    let change = style.remove_layer("water").unwrap();
    assert_eq!(change, StyleChange::LayerRemoved { layer: "water".into(), index: 1 });
    assert_eq!(change.rebuild(), Rebuild::Paint);
    assert_eq!(change.layer(), Some("water"));
    assert_eq!(ids(&style), ["bg", "roads", "labels"]);
    let text = fails(&base(), |s| s.remove_layer("raods"), DiagnosticKind::UnknownLayer);
    assert!(text.contains("did you mean \"roads\"?"), "{text}");
}

#[test]
fn set_paint_properties() {
    let mut style = base();
    assert_eq!(style.set_layer_property("roads", "color", json!("#ff0000")).unwrap(), paint("roads"));
    assert_eq!(style.set_layer_property("roads", "color", json!("#ff0000")).unwrap(), StyleChange::None, "unchanged");
    assert_eq!(
        style.set_layer_property("roads", "width", json!("interpolate(linear, zoom, 10 => 1, 16 => 8)")).unwrap(),
        paint("roads")
    );
    // Paint that reads feature state is stored per feature, like data-driven paint: setting it rebuilds the layer.
    assert_eq!(
        style.set_layer_property("roads", "color", json!("state.hover ? @water : #ffffff")).unwrap(),
        layout("roads")
    );
    assert_eq!(style.set_layer_property("bg", "color", json!("@water")).unwrap(), paint("bg"));
    assert_eq!(style.set_layer_property("roads", "transition", json!(0)).unwrap(), paint("roads"));

    let LayerKind::Line(line) = &style.layer("roads").unwrap().kind else { panic!() };
    let palette = style.palette(None);
    let cx = EvalContext::new(&palette).with_zoom(13.0);
    assert_eq!(line.paint.width.eval(&cx), 4.5);
    assert_eq!(line.paint.color.eval(&cx), Color::WHITE);
    assert_eq!(style.layer_transition_ms(style.layer("roads").unwrap()), 0);
    assert_eq!(paint("x").rebuild(), Rebuild::Paint);
}

#[test]
fn per_feature_paint_values_need_a_rebuild() {
    let mut style = base();
    // To and from per-feature values: the tile buckets store them.
    assert_eq!(style.set_layer_property("roads", "width", json!("get('lanes') ?? 1")).unwrap(), layout("roads"));
    assert_eq!(style.set_layer_property("roads", "width", json!("get('lanes') ?? 2")).unwrap(), layout("roads"));
    assert_eq!(style.set_layer_property("roads", "width", json!(3)).unwrap(), layout("roads"));
    assert_eq!(style.set_layer_property("roads", "width", json!(4)).unwrap(), paint("roads"));
    let feature = SimpleFeature::new(GeometryType::Line).with("lanes", 6.0);
    style.set_layer_property("roads", "width", json!("lanes")).unwrap();
    let LayerKind::Line(line) = &style.layer("roads").unwrap().kind else { panic!() };
    assert_eq!(line.paint.width.eval(&EvalContext::new(&Palette::new()).with_feature(&feature)), 6.0);
}

#[test]
fn set_layout_and_common_fields() {
    let mut style = base();
    assert_eq!(style.set_layer_property("labels", "text_size", json!(14)).unwrap(), layout("labels"));
    assert_eq!(style.set_layer_property("labels", "font", json!("regular")).unwrap(), StyleChange::None);
    assert_eq!(style.set_layer_property("labels", "font", json!(null)).unwrap(), layout("labels"));
    assert_eq!(style.set_layer_property("roads", "cap", json!("round")).unwrap(), layout("roads"));
    assert_eq!(style.set_layer_property("roads", "minzoom", json!(8)).unwrap(), layout("roads"));
    assert_eq!(style.set_layer_property("roads", "visible", json!(false)).unwrap(), layout("roads"));
    assert_eq!(style.set_layer_property("roads", "interactive", json!(true)).unwrap(), layout("roads"));
    assert_eq!(style.set_layer_property("roads", "source_layer", json!("roads")).unwrap(), layout("roads"));
    assert_eq!(style.set_layer_property("roads", "filter", json!("class == 'primary'")).unwrap(), layout("roads"));
    assert_eq!(
        style.set_layer_property("labels", "accessibility", json!({ "label": "'Place: ' + name" })).unwrap(),
        layout("labels")
    );
    let roads = style.layer("roads").unwrap();
    assert!(!roads.visible);
    assert!(!roads.is_visible_at(10.0));
    assert_eq!(roads.minzoom, 8.0);
    assert_eq!(roads.source_layer.as_deref(), Some("roads"));
    let LayerKind::Symbol(symbol) = &style.layer("labels").unwrap().kind else { panic!() };
    assert_eq!(symbol.layout.text_size.constant(), Some(&14.0));
    assert_eq!(symbol.layout.font, None);
    assert_eq!(layout("x").rebuild(), Rebuild::Layout);
}

#[test]
fn null_resets_to_the_default() {
    let mut style = base();
    assert_eq!(style.set_layer_property("roads", "width", json!(null)).unwrap(), paint("roads"));
    assert_eq!(style.set_layer_property("roads", "width", json!(null)).unwrap(), StyleChange::None);
    assert_eq!(style.set_layer_property("roads", "filter", json!(null)).unwrap(), layout("roads"));
    assert_eq!(style.set_layer_property("roads", "minzoom", json!(null)).unwrap(), StyleChange::None);
    let roads = style.layer("roads").unwrap();
    assert!(roads.filter.is_none());
    let LayerKind::Line(line) = &roads.kind else { panic!() };
    assert_eq!(line.paint.width.constant(), Some(&1.0));
}

#[test]
fn nested_keys() {
    let mut style = base();
    // Setting a key of an unset group creates the group: a box appears, which changes collisions.
    assert_eq!(style.set_layer_property("labels", "text_background.radius", json!(8)).unwrap(), layout("labels"));
    assert_eq!(style.set_layer_property("labels", "text_background.radius", json!(20)).unwrap(), paint("labels"));
    assert_eq!(style.set_layer_property("labels", "text_background.color", json!("@land")).unwrap(), paint("labels"));
    assert_eq!(style.set_layer_property("labels", "text_background.padding", json!([8, 4])).unwrap(), layout("labels"));
    assert_eq!(style.set_layer_property("labels", "text_background.shadow.blur", json!(2)).unwrap(), paint("labels"));
    assert_eq!(style.set_layer_property("labels", "text_background.shadow.blur", json!(2)).unwrap(), StyleChange::None);
    // Replacing the whole group: paint when only paint values differ, layout when padding does.
    let group = |padding: serde_json::Value| json!({ "color": "#ffffff", "radius": 4, "padding": padding });
    style.set_layer_property("labels", "text_background", group(json!([8, 4]))).unwrap();
    assert_eq!(
        style.set_layer_property("labels", "text_background", group(json!([8, 4])).clone()).unwrap(),
        StyleChange::None
    );
    let mut other = group(json!([8, 4]));
    other["radius"] = json!(9);
    assert_eq!(style.set_layer_property("labels", "text_background", other).unwrap(), paint("labels"));
    assert_eq!(style.set_layer_property("labels", "text_background", group(json!([1, 1]))).unwrap(), layout("labels"));
    assert_eq!(style.set_layer_property("labels", "text_background", json!(null)).unwrap(), layout("labels"));
    // Shadows hold only paint values.
    style.add_layer_json(r#"{ "id": "dots", "type": "circle", "source": "points" }"#, None).unwrap();
    assert_eq!(style.set_layer_property("dots", "shadow.offset", json!([0, 2])).unwrap(), paint("dots"));
    assert_eq!(style.set_layer_property("dots", "shadow", json!(null)).unwrap(), paint("dots"));

    let text = fails(
        &style,
        |s| s.set_layer_property("labels", "text_background.radiu", json!(1)),
        DiagnosticKind::UnknownKey,
    );
    assert!(text.contains("unknown key `radiu` in `text_background`"), "{text}");
    assert!(text.contains("at layers[3].text_background.radiu (layer \"labels\")"), "{text}");
    assert!(text.contains("did you mean `radius`?"), "{text}");
    let text = fails(
        &style,
        |s| s.set_layer_property("labels", "text_background.shadow.blurr", json!(1)),
        DiagnosticKind::UnknownKey,
    );
    assert!(text.contains("unknown key `blurr` in `shadow`"), "{text}");
    let text = fails(
        &style,
        |s| s.set_layer_property("labels", "text_background.radius", json!(-1)),
        DiagnosticKind::InvalidValue,
    );
    assert!(text.contains("at layers[3].text_background.radius"), "{text}");
}

#[test]
fn set_property_errors() {
    let style = base();
    let text = fails(&style, |s| s.set_layer_property("roads", "widht", json!(1)), DiagnosticKind::UnknownKey);
    assert!(text.contains("error[unknown-key]"), "unknown keys are errors here:\n{text}");
    assert!(text.contains("did you mean `width`?"), "{text}");
    fails(&style, |s| s.set_layer_property("roads", "text_size", json!(1)), DiagnosticKind::UnknownKey);
    let text = fails(&style, |s| s.set_layer_property("roads", "opacity", json!(2)), DiagnosticKind::InvalidValue);
    assert!(text.contains("`opacity` must be between 0 and 1, found 2"), "{text}");
    assert!(text.contains(" --> 1:1 at layers[2].opacity (layer \"roads\")"), "{text}");
    let text =
        fails(&style, |s| s.set_layer_property("roads", "width", json!("2 * ")), DiagnosticKind::ExpressionSyntax);
    assert!(text.contains("1 | \"2 * \""), "the snippet shows the value:\n{text}");
    fails(&style, |s| s.set_layer_property("roads", "width", json!("'wide'")), DiagnosticKind::TypeMismatch);
    fails(&style, |s| s.set_layer_property("roads", "dasharray", json!("rank")), DiagnosticKind::InvalidDependency);
    fails(&style, |s| s.set_layer_property("roads", "filter", json!("state.hover")), DiagnosticKind::InvalidDependency);
    fails(&style, |s| s.set_layer_property("roads", "color", json!("@nope")), DiagnosticKind::UnknownToken);
    fails(&style, |s| s.set_layer_property("labels", "font", json!("bold")), DiagnosticKind::UnknownFont);
    fails(&style, |s| s.set_layer_property("roads", "maxzoom", json!(0)), DiagnosticKind::InvalidValue);
    fails(&style, |s| s.set_layer_property("roads", "source_layer", json!(null)), DiagnosticKind::SourceLayer);
    fails(&style, |s| s.set_layer_property("labels", "source_layer", json!("x")), DiagnosticKind::SourceLayer);
    fails(&style, |s| s.set_layer_property("bg", "filter", json!("true")), DiagnosticKind::SourceLayer);
    fails(&style, |s| s.set_layer_property("nope", "width", json!(1)), DiagnosticKind::UnknownLayer);
    for key in ["id", "type", "source"] {
        let text = fails(&style, |s| s.set_layer_property("roads", key, json!("x")), DiagnosticKind::InvalidValue);
        assert!(text.contains(&format!("a layer's `{key}` can't be changed")), "{text}");
    }
}

#[test]
fn set_property_warnings() {
    let mut style = base();
    // Removing the text leaves a symbol layer that draws nothing: warned once, not on every later edit.
    assert_eq!(style.set_layer_property("labels", "text", json!(null)).unwrap(), layout("labels"));
    assert_eq!(style.warnings().len(), 1);
    assert_eq!(style.warnings()[0].kind, DiagnosticKind::NoEffect);
    style.set_layer_property("labels", "text_size", json!(20)).unwrap();
    style.set_layer_property("labels", "text_color", json!("#333333")).unwrap();
    assert_eq!(style.warnings().len(), 1);
    // Deprecated spellings are still accepted, with a warning.
    assert_eq!(style.set_layer_property("roads", "miter-limit", json!(3)).unwrap(), layout("roads"));
    assert_eq!(style.warnings().last().unwrap().kind, DiagnosticKind::Deprecated);
}

#[test]
fn set_filter() {
    let mut style = base();
    assert_eq!(style.set_filter("roads", "class in ['primary', 'secondary']").unwrap(), layout("roads"));
    assert_eq!(style.set_filter("roads", "class in ['primary', 'secondary']").unwrap(), StyleChange::None);
    assert_eq!(
        style.set_filter("roads", "class in [ 'primary','secondary' ]").unwrap(),
        StyleChange::None,
        "same tree"
    );
    let roads = |style: &Style| style.layer("roads").unwrap().clone();
    let feature = SimpleFeature::new(GeometryType::Line).with("class", "secondary");
    let palette = Palette::new();
    assert!(roads(&style).matches(&EvalContext::new(&palette).with_feature(&feature)));
    assert_eq!(style.set_filter("roads", "  ").unwrap(), layout("roads"));
    assert!(roads(&style).filter.is_none());
    assert_eq!(style.set_filter("roads", "").unwrap(), StyleChange::None);
    assert_eq!(style.set_filter("roads", "true").unwrap(), StyleChange::None, "`true` is the same as no filter");
    assert_eq!(style.set_filter("roads", "zoom >= 12").unwrap(), layout("roads"));

    let text = fails(&base(), |s| s.set_filter("roads", "class ==="), DiagnosticKind::ExpressionSyntax);
    assert!(text.contains(" --> 1:"), "{text}");
    assert!(text.contains("1 | class ==="), "the snippet is the filter text:\n{text}");
    fails(&base(), |s| s.set_filter("roads", "'x' + rank"), DiagnosticKind::TypeMismatch);
    fails(&base(), |s| s.set_filter("roads", "state.hover"), DiagnosticKind::InvalidDependency);
    fails(&base(), |s| s.set_filter("bg", "true"), DiagnosticKind::SourceLayer);
    fails(&base(), |s| s.set_filter("nope", "true"), DiagnosticKind::UnknownLayer);
}

#[test]
fn sources() {
    let mut style = base();
    let change =
        style.add_source_json("extra", r#"{ "type": "geojson", "data": "extra.json", "cluster": true }"#).unwrap();
    assert_eq!(change, StyleChange::SourceAdded { source: "extra".into() });
    assert_eq!(change.rebuild(), Rebuild::Source);
    assert_eq!(change.layer(), None);
    assert!(style.source("extra").is_some());
    style.add_layer_json(r#"{ "id": "extra", "type": "circle", "source": "extra" }"#, None).unwrap();

    let text = fails(&style, |s| s.remove_source("extra"), DiagnosticKind::InvalidValue);
    assert!(text.contains("source \"extra\" is used by layer \"extra\""), "{text}");
    let text = fails(&style, |s| s.remove_source("tiles"), DiagnosticKind::InvalidValue);
    assert!(text.contains("is used by layers \"water\", \"roads\""), "{text}");
    let text = fails(&style, |s| s.remove_source("unusd"), DiagnosticKind::UnknownSource);
    assert!(text.contains("did you mean \"unused\"?"), "{text}");
    assert_eq!(style.remove_source("unused").unwrap(), StyleChange::SourceRemoved { source: "unused".into() });
    assert!(style.source("unused").is_none());

    fails(
        &style,
        |s| s.add_source_json("points", r#"{ "type": "geojson", "data": "x" }"#),
        DiagnosticKind::InvalidValue,
    );
    fails(&style, |s| s.add_source_json("", r#"{ "type": "geojson", "data": "x" }"#), DiagnosticKind::InvalidValue);
    fails(&style, |s| s.add_source_json("new", r#"{ "type": "geojson" }"#), DiagnosticKind::MissingKey);
    fails(
        &style,
        |s| s.add_source_json("new", r#"{ "type": "pmtiles", "url": "x.pmtiles" }"#),
        DiagnosticKind::Unsupported,
    );
    let text = fails(
        &style,
        |s| s.add_source_json("new", r#"{ "type": "vector", "tiles": ["https://x/{z}/{x}.pbf"] }"#),
        DiagnosticKind::InvalidValue,
    );
    assert!(text.contains("sources.new.tiles[0]"), "{text}");
    fails(&style, |s| s.add_source_json("new", "{"), DiagnosticKind::JsonSyntax);

    // A layer can use the new source right away.
    style.add_source_json("roads2", r#"{ "type": "vector", "tilejson": "https://example.com/roads.json" }"#).unwrap();
    style
        .add_layer_json(r#"{ "id": "r2", "type": "line", "source": "roads2", "source_layer": "roads" }"#, None)
        .unwrap();
    assert_eq!(style.layers_using_source("roads2").count(), 1);
}

#[test]
fn edits_keep_derived_data_consistent() {
    let mut style = base();
    style.set_layer_property("roads", "width", json!("get('lanes') * 2")).unwrap();
    style.set_filter("roads", "has('surface') && localized_name() != null").unwrap();
    let keys = style.layer("roads").unwrap().feature_keys();
    assert!(keys.keys.contains("lanes") && keys.keys.contains("surface") && !keys.keys.contains("class"));
    assert!(keys.localized_names);
    assert!(style.layer("roads").unwrap().uses_language());
    let mut expressions = 0;
    style.layer("roads").unwrap().for_each_expression(|_| expressions += 1);
    assert!(expressions >= 2);
}
