//! The realistic OpenMapTiles style in `tests/data`: it loads cleanly, uses every property, and evaluates as
//! expected. Also the model API: sources, fonts, palettes and themes.

use std::collections::BTreeSet;

use level_style::{
    Anchor, ClusterOp, Color, EvalClass, EvalContext, GeoJsonData, GeometryType, LayerKind, LayerType, LineCap,
    LineJoin, Palette, PropertySpec, SimpleFeature, Source, Style, SymbolPlacement, TextJustify, TextTransform,
    TileSource, Value,
};

fn text() -> String {
    std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/openmaptiles.jsonc")).unwrap()
}

fn style() -> Style {
    Style::from_jsonc(&text()).unwrap_or_else(|e| panic!("{e}"))
}

fn color(hex: &str) -> Color {
    Color::parse(hex).unwrap()
}

fn close(a: Color, b: Color) -> bool {
    a.to_array().iter().zip(b.to_array()).all(|(x, y)| (x - y).abs() < 1e-4)
}

#[test]
fn loads_without_warnings() {
    let style = style();
    assert!(style.warnings().is_empty(), "{:#?}", style.warnings());
    assert_eq!(style.version(), 1);
    assert_eq!(style.name(), Some("Level Test (OpenMapTiles)"));
    assert_eq!(style.metadata()["revision"], serde_json::json!(3));
    assert_eq!(style.transition_ms(), 250);
    assert_eq!(style.layers().len(), 63);
    let types: BTreeSet<LayerType> = style.layers().iter().map(|l| l.layer_type()).collect();
    assert_eq!(types.len(), 5, "every layer type is used");
}

/// Every property of every layer type (and every common field) is set explicitly somewhere in the style.
#[test]
fn uses_every_property() {
    let json: serde_json::Value = jsonc_parser::parse_to_serde_value(&text(), &Default::default()).unwrap();
    let layers = json["layers"].as_array().unwrap();
    fn paths(prefix: &str, specs: &[PropertySpec], out: &mut Vec<String>) {
        for spec in specs {
            let path = format!("{prefix}{}", spec.name);
            out.push(path.clone());
            paths(&format!("{path}."), spec.children, out);
        }
    }
    let used = |layer_type: &str, path: &str| {
        layers.iter().filter(|l| l["type"] == layer_type).any(|l| {
            let mut value = l;
            for part in path.split('.') {
                value = &value[part];
            }
            !value.is_null()
        })
    };
    let mut missing = Vec::new();
    for layer_type in LayerType::ALL {
        let specs: Vec<PropertySpec> = layer_type.properties().into_iter().copied().collect();
        let mut all = Vec::new();
        paths("", &specs, &mut all);
        for path in all {
            if !used(layer_type.as_str(), &path) {
                missing.push(format!("{layer_type}.{path}"));
            }
        }
    }
    for common in ["filter", "minzoom", "maxzoom", "visible", "transition", "interactive", "accessibility"] {
        if !layers.iter().any(|l| !l[common].is_null()) {
            missing.push(common.to_string());
        }
    }
    assert!(missing.is_empty(), "properties not used by the realistic style: {missing:?}");
}

#[test]
fn sources() {
    let style = style();
    let Some(Source::Vector(omt)) = style.source("openmaptiles") else { panic!() };
    assert_eq!(omt.tiles, TileSource::TileJson("https://tiles.openfreemap.org/planet".into()));
    assert_eq!(omt.maxzoom, Some(14));
    assert_eq!(omt.minzoom, None);
    assert_eq!(omt.minzoom_or_default(), 0);
    assert!(style.source("openmaptiles").unwrap().attribution().unwrap().contains("OpenStreetMap"));

    let Some(Source::Vector(contours)) = style.source("contours") else { panic!() };
    let TileSource::Templates(templates) = &contours.tiles else { panic!() };
    assert_eq!(templates.len(), 2);
    assert_eq!(contours.bounds, Some([-124.9, 41.9, -116.4, 46.3]));
    assert_eq!((contours.minzoom, contours.maxzoom), (Some(9), Some(13)));

    let Some(Source::GeoJson(incidents)) = style.source("incidents") else { panic!() };
    assert!(incidents.cluster);
    assert_eq!(incidents.cluster_radius, 60.0);
    assert_eq!(incidents.cluster_max_zoom, 14);
    assert_eq!(incidents.max_zoom, 16);
    assert_eq!(incidents.buffer, 64);
    assert_eq!(incidents.tolerance, 0.5);
    assert_eq!(incidents.promote_id.as_deref(), Some("incident_id"));
    let GeoJsonData::Inline(data) = &incidents.data else { panic!() };
    assert_eq!(data["features"].as_array().unwrap().len(), 3);
    let ops: Vec<(String, ClusterOp)> = incidents.cluster_properties.iter().map(|(k, v)| (k.clone(), v.op)).collect();
    assert_eq!(ops.len(), 5);
    let worst = &incidents.cluster_properties["worst"];
    let point = SimpleFeature::new(GeometryType::Point).with("severity", 4.0);
    let palette = Palette::new();
    assert_eq!(worst.value.eval_number(&EvalContext::new(&palette).with_feature(&point)), Some(4.0));
    let any_open = &incidents.cluster_properties["any_open"];
    let open = SimpleFeature::new(GeometryType::Point).with("status", "open");
    assert_eq!(any_open.value.eval_bool(&EvalContext::new(&palette).with_feature(&open)), Some(true));

    let Some(Source::GeoJson(route)) = style.source("route") else { panic!() };
    assert_eq!(route.data, GeoJsonData::Url("https://example.com/route.geojson".into()));
    assert!(!route.cluster);
    assert_eq!(route.cluster_max_zoom, 17, "defaults to max_zoom - 1");
    assert_eq!(style.layers_using_source("route").count(), 2);
}

#[test]
fn fonts() {
    let style = style();
    assert_eq!(style.fonts().len(), 5);
    assert_eq!(style.font_stack(Some("medium")).unwrap(), ["Familjen Grotesk Medium", "Noto Sans Medium"]);
    assert_eq!(style.font_stack(None).unwrap(), ["Noto Sans Regular"]);
    assert_eq!(style.font_stack(Some("nope")), None);
    let Some(LayerKind::Symbol(label)) = style.layer("road-label").map(|l| &l.kind) else { panic!() };
    assert_eq!(label.layout.font.as_deref(), Some("regular"));
}

#[test]
fn palettes_and_themes() {
    let style = style();
    let base = style.palette(None);
    assert_eq!(base.get("land"), Some(color("#f3f3f1")));
    // Aliases and derived tokens resolve, per theme.
    assert_eq!(base.get("halo"), base.get("land"));
    let expected_line = color("#e0dfdc").lerp(Color::BLACK, 0.08);
    assert!(close(base.get("building_line").unwrap(), expected_line));
    assert!(close(base.get("danger").unwrap(), Color::from_hsla(350.0, 0.7, 0.5, 1.0)));
    assert!(close(base.get("shadow").unwrap(), Color::new(0.0, 0.0, 0.0, 0.25)));

    let dark = style.palette(Some("dark"));
    assert_eq!(dark.get("land"), Some(color("#111111")));
    assert_eq!(dark.get("halo"), Some(color("#111111")), "the alias follows the theme");
    let dark_line = color("#222222").lerp(Color::BLACK, 0.08);
    assert!(close(dark.get("building_line").unwrap(), dark_line), "derived tokens follow the theme");
    assert_eq!(dark.get("accent"), base.get("accent"), "tokens a theme doesn't override stay");
    assert_eq!(style.palette(Some("unknown")), base, "unknown themes fall back to the base palette");
    assert_eq!(style.themes().keys().collect::<Vec<_>>(), ["dark", "sepia"]);
    let sepia = style.palette(Some("sepia"));
    assert_eq!(sepia.get("halo"), Some(color("#f6eedb")), "a theme may override an alias");

    // Animated theme switch: blend palettes, then evaluate against the blend.
    let mid = Palette::lerp(&base, &dark, 0.5);
    assert!(close(mid.get("land").unwrap(), color("#f3f3f1").lerp(color("#111111"), 0.5)));
    let background = style.layer("background").unwrap();
    let LayerKind::Background(bg) = &background.kind else { panic!() };
    assert!(bg.paint.color.uses_palette());
    assert_eq!(bg.paint.color.class(), EvalClass::CONSTANT);
    assert_eq!(bg.paint.color.constant(), None, "palette colours aren't constants");
    let at = |palette: &Palette| bg.paint.color.eval(&EvalContext::new(palette));
    assert_eq!(at(&base), color("#f3f3f1"));
    assert_eq!(at(&dark), color("#111111"));
    assert!(close(at(&mid), mid.get("land").unwrap()));
}

#[test]
fn layer_properties() {
    let style = style();
    let palette = style.palette(None);
    let cx = |zoom: f64| EvalContext::new(&palette).with_zoom(zoom);

    let motorway = style.layer("road-motorway").unwrap();
    let LayerKind::Line(line) = &motorway.kind else { panic!() };
    assert_eq!(line.layout.cap, LineCap::Round);
    assert_eq!(line.layout.join, LineJoin::Round);
    assert_eq!(line.paint.width.class(), EvalClass::ZOOM);
    assert_eq!(line.paint.width.eval(&cx(5.0)), 0.5);
    assert_eq!(line.paint.width.eval(&cx(18.0)), 28.0);
    assert_eq!(motorway.transition_ms, Some(0));
    assert_eq!(style.layer_transition_ms(motorway), 0);
    assert_eq!(style.layer_transition_ms(style.layer("road-trunk").unwrap()), 250);
    assert!(motorway.is_visible_at(5.0) && !motorway.is_visible_at(4.9));

    let trunk_casing = style.layer("road-trunk-casing").unwrap();
    let LayerKind::Line(casing) = &trunk_casing.kind else { panic!() };
    assert_eq!(casing.layout.miter_limit, 3.0);

    let primary = style.layer("road-primary").unwrap();
    let LayerKind::Line(primary_line) = &primary.kind else { panic!() };
    assert_eq!(primary_line.paint.color.class(), EvalClass::STATE);
    assert!(primary_line.paint.color.uses_palette());
    assert_eq!(primary_line.paint.width.class(), EvalClass::ZOOM_AND_FEATURE);
    assert!(primary.interactive);

    let stream = style.layer("waterway-stream").unwrap();
    let LayerKind::Line(stream_line) = &stream.kind else { panic!() };
    let dashes = stream_line.paint.dasharray.as_ref().unwrap();
    assert_eq!(dashes.eval(&cx(14.0)), vec![4.0, 2.0]);
    assert_eq!(dashes.eval(&cx(17.0)), vec![6.0, 3.0]);

    let grass = style.layer("landcover-grass").unwrap();
    let LayerKind::Fill(fill) = &grass.kind else { panic!() };
    assert!(!fill.layout.antialias);

    let park = style.layer("park").unwrap();
    let LayerKind::Fill(park_fill) = &park.kind else { panic!() };
    assert!(park_fill.paint.outline_color.as_ref().unwrap().uses_palette());
    let label = &park.accessibility.as_ref().unwrap().label;
    let named = SimpleFeature::new(GeometryType::Polygon).with("name", "Forest Park");
    let unnamed = SimpleFeature::new(GeometryType::Polygon);
    assert_eq!(label.eval(&EvalContext::new(&palette).with_feature(&named)), "Forest Park");
    assert_eq!(label.eval(&EvalContext::new(&palette).with_feature(&unnamed)), "Park");

    let debug = style.layer("debug-tile-lines").unwrap();
    assert!(!debug.visible && !debug.is_visible_at(10.0));
}

#[test]
fn symbol_layers() {
    let style = style();
    let palette = style.palette(None);
    let poi = style.layer("poi-major").unwrap();
    let LayerKind::Symbol(symbol) = &poi.kind else { panic!() };
    assert_eq!(symbol.layout.placement, SymbolPlacement::Point);
    assert_eq!(
        symbol.layout.text_variable_anchors.as_deref(),
        Some(&[Anchor::Top, Anchor::Bottom, Anchor::Left, Anchor::Right][..])
    );
    assert_eq!(symbol.layout.text_justify.constant(), Some(&TextJustify::Auto));
    assert_eq!(symbol.layout.icon_anchor.constant(), Some(&Anchor::Bottom));
    assert_eq!(symbol.layout.icon_offset.constant(), Some(&[0.0, -2.0]));
    assert!(symbol.layout.optional);
    let hospital =
        SimpleFeature::new(GeometryType::Point).with("class", "hospital").with("rank", 2.0).with("name", "OHSU");
    let cx = EvalContext::new(&palette).with_zoom(16.0).with_feature(&hospital);
    assert_eq!(symbol.layout.icon.as_ref().unwrap().eval(&cx), "hospital_11");
    assert_eq!(symbol.layout.sort_key.as_ref().unwrap().eval(&cx), 2.0);
    assert_eq!(poi.sort_key().unwrap().eval(&cx), 2.0);
    assert_eq!(symbol.paint.icon_color.eval(&cx), palette.get("danger").unwrap());
    assert_eq!(symbol.layout.icon_size.eval(&cx), 1.0);
    assert!(poi.matches(&cx));
    let keys = poi.feature_keys();
    assert!(keys.localized_names);
    for key in ["class", "rank", "name", "name:en", "name:latin"] {
        assert!(keys.keys.contains(key), "{key}: {:?}", keys.keys);
    }

    let shield = style.layer("road-shield").unwrap();
    let LayerKind::Symbol(shield_symbol) = &shield.kind else { panic!() };
    assert_eq!(shield_symbol.layout.placement, SymbolPlacement::LineCenter);
    let background = shield_symbol.paint.text_background.as_ref().unwrap();
    assert_eq!(background.padding.constant(), Some(&[6.0, 2.0]));
    assert_eq!(background.radius.constant(), Some(&100.0));
    let shadow = background.shadow.as_ref().unwrap();
    assert!(shadow.color.uses_palette());
    assert_eq!(shadow.offset.constant(), Some(&[0.0, 1.0]));
    let interstate = SimpleFeature::new(GeometryType::Line).with("network", "us-interstate");
    let cx = EvalContext::new(&palette).with_feature(&interstate);
    assert_eq!(background.color.eval(&cx), color("#1d4f91"));
    assert_eq!(background.color.class(), EvalClass::FEATURE);

    let ocean = style.layer("water-name-ocean").unwrap();
    let LayerKind::Symbol(ocean_symbol) = &ocean.kind else { panic!() };
    assert_eq!(ocean_symbol.layout.text_transform.constant(), Some(&TextTransform::Uppercase));
    assert_eq!(ocean_symbol.layout.text_slant.constant(), Some(&12.0));
    assert!(ocean.uses_language());

    let villages = style.layer("place-village").unwrap();
    let LayerKind::Symbol(village) = &villages.kind else { panic!() };
    let suburb = SimpleFeature::new(GeometryType::Point).with("class", "suburb");
    let cx = EvalContext::new(&palette).with_feature(&suburb);
    assert_eq!(village.layout.text_transform.eval(&cx), TextTransform::Uppercase);
    assert_eq!(village.layout.text_transform.class(), EvalClass::FEATURE);

    let peak = style.layer("mountain-peak").unwrap();
    let LayerKind::Symbol(peak_symbol) = &peak.kind else { panic!() };
    let hood = SimpleFeature::new(GeometryType::Point).with("name", "Mount Hood").with("ele", 3428.7).with("rank", 1.0);
    let cx = EvalContext::new(&palette).with_feature(&hood).with_language("de");
    assert_eq!(peak_symbol.layout.text.as_ref().unwrap().eval(&cx), "Mount Hood\n3429 m");
}

#[test]
fn circles_and_state() {
    let style = style();
    let palette = style.palette(None);
    let incidents = style.layer("incidents").unwrap();
    let LayerKind::Circle(circle) = &incidents.kind else { panic!() };
    assert_eq!(circle.paint.radius.class(), EvalClass::FEATURE | EvalClass::STATE);
    let fire = SimpleFeature::new(GeometryType::Point).with("kind", "fire").with("severity", 9.0);
    let selected = std::collections::HashMap::from([("selected".to_string(), Value::Bool(true))]);
    let cx = EvalContext::new(&palette).with_feature(&fire);
    assert_eq!(circle.paint.radius.eval(&cx), 11.0, "no state: 6 + clamp(9, 1, 5)");
    assert_eq!(circle.paint.radius.eval(&cx.with_state(&selected)), 14.0);
    assert_eq!(circle.paint.color.eval(&cx), palette.get("danger").unwrap());
    assert_eq!(circle.paint.stroke_width.eval(&cx), 1.5);
    assert_eq!(incidents.transition_ms, Some(150));

    let clusters = style.layer("incident-clusters").unwrap();
    let LayerKind::Circle(cluster) = &clusters.kind else { panic!() };
    let big = SimpleFeature::new(GeometryType::Point).with("point_count", 150.0).with("any_open", true);
    let cx = EvalContext::new(&palette).with_feature(&big);
    assert_eq!(cluster.paint.radius.eval(&cx), 24.0);
    assert_eq!(cluster.paint.shadow.as_ref().unwrap().blur.constant(), Some(&6.0));
    assert!(clusters.matches(&cx));
    let plain = SimpleFeature::new(GeometryType::Point);
    assert!(!clusters.matches(&EvalContext::new(&palette).with_feature(&plain)));

    let halo = style.layer("incident-halo").unwrap();
    let LayerKind::Circle(halo_circle) = &halo.kind else { panic!() };
    assert_eq!(halo_circle.paint.blur.constant(), Some(&0.6));
}

#[test]
fn filters() {
    let style = style();
    let palette = Palette::new();
    let road = |class: &str, brunnel: Option<&str>| {
        let mut f = SimpleFeature::new(GeometryType::Line).with("class", class);
        if let Some(b) = brunnel {
            f.set("brunnel", b);
        }
        f
    };
    let secondary = style.layer("road-secondary").unwrap();
    let matches = |f: &SimpleFeature| secondary.matches(&EvalContext::new(&palette).with_feature(f).with_zoom(12.0));
    assert!(matches(&road("secondary", None)));
    assert!(matches(&road("tertiary", Some("ford"))));
    assert!(!matches(&road("secondary", Some("bridge"))));
    assert!(!matches(&road("primary", None)));
    // Without a feature, feature reads are null: `class in [...]` is false.
    assert!(!secondary.matches(&EvalContext::new(&palette)));
    // Layers without a filter match everything.
    assert!(style.layer("background").unwrap().matches(&EvalContext::new(&palette)));
    let area = style.layer("aeroway-area").unwrap();
    let polygon = SimpleFeature::new(GeometryType::Polygon);
    let line = SimpleFeature::new(GeometryType::Line);
    assert!(area.matches(&EvalContext::new(&palette).with_feature(&polygon)));
    assert!(!area.matches(&EvalContext::new(&palette).with_feature(&line)));
}

#[test]
fn zoom_and_feature_values_blend_exactly() {
    let style = style();
    let palette = Palette::new();
    let primary = style.layer("road-primary").unwrap();
    let LayerKind::Line(line) = &primary.kind else { panic!() };
    let ramp = SimpleFeature::new(GeometryType::Line).with("ramp", 1.0);
    let at = |zoom: f64| line.paint.width.eval(&EvalContext::new(&palette).with_feature(&ramp).with_zoom(zoom));
    // A tile at z13 is shown from 13 to 14; the stops are the outer interpolate's.
    let stops = line.paint.width.zoom_stops(13.0, 14.0);
    assert_eq!((stops.lower, stops.upper), (8.0, 18.0));
    let (a, b) = (at(stops.lower), at(stops.upper));
    for zoom in [13.0, 13.25, 13.5, 14.0] {
        let blended = a + (b - a) * f64::from(stops.factor(zoom));
        assert!((blended - at(zoom)).abs() < 1e-5, "{zoom}: {blended} vs {}", at(zoom));
    }
    // A constant property: both samples at the tile zoom, factor 0.
    let LayerKind::Line(motorway) = &style.layer("road-motorway").unwrap().kind else { panic!() };
    let fixed = motorway.paint.color.zoom_stops(13.0, 14.0);
    assert_eq!((fixed.lower, fixed.upper, fixed.factor(13.7)), (13.0, 13.0, 0.0));
}

#[test]
fn every_layer_is_well_formed() {
    let style = style();
    let mut ids = BTreeSet::new();
    for layer in style.layers() {
        assert!(ids.insert(layer.id.clone()), "duplicate id {}", layer.id);
        if layer.layer_type().has_features() {
            let source = layer.source.as_deref().unwrap();
            match style.source(source).unwrap() {
                Source::Vector(_) => assert!(layer.source_layer.is_some(), "{}", layer.id),
                Source::GeoJson(_) => assert!(layer.source_layer.is_none(), "{}", layer.id),
                _ => unreachable!(),
            }
        } else {
            assert!(layer.source.is_none());
        }
        assert!(layer.minzoom < layer.maxzoom);
    }
}
