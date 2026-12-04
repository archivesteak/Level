use level_core::bucket::Builder;
use level_core::geojson::{FeatureId, feature_key};
use level_core::state::FeaturePaint;
use level_core::symbol::SymbolResources;
use level_geometry::vertex::CirclePaintVertex;
use level_mvt::{GeomType, LayerWriter, TileWriter, Value as MvtValue};
use level_style::{Color, PaletteColor};
use level_text::FontLibrary;
use serde_json::json;

use super::*;
use crate::style::{CompiledStyle, MapStyle};
use crate::tiles::next_build;

const MS: u64 = 1_000_000;

/// A tile with, in layer `places`, points 4 and 5 (named) and a point keyed by the GeoJSON id `"cafe"`.
fn tile() -> Vec<u8> {
    let mut layer = LayerWriter::new("places");
    for (id, x) in [(4, 1000), (5, 2000), (feature_key(&FeatureId::from("cafe")), 3000)] {
        let mut point = layer.feature(GeomType::Point);
        point.set_id(id);
        point.property("name", MvtValue::String("Place"));
        point.points(&[[x, 2000]]);
        point.finish();
    }
    let mut tile = TileWriter::new();
    tile.push_layer(&layer);
    tile.finish()
}

fn style() -> CompiledStyle {
    let style = MapStyle::from_jsonc(
        r##"{
          "version": 1,
          "transition": 1000,
          "fonts": { "default": ["Noto Sans Regular"] },
          "sources": { "base": { "type": "vector", "tiles": ["https://t/{z}/{x}/{y}.pbf"] } },
          "layers": [
            { "id": "dots", "type": "circle", "source": "base", "source_layer": "places",
              "radius": "state.big ? 10 : 2", "color": "state.big ? #ff0000 : #0000ff" },
            { "id": "names", "type": "symbol", "source": "base", "source_layer": "places", "text": "name",
              "text_color": "state.on ? #ff0000 : #000000" }
          ]
        }"##,
    )
    .unwrap();
    let resources = Arc::new(SymbolResources::new(Arc::new(FontLibrary::with_builtin_fonts())));
    CompiledStyle::compile(&style, &resources, None)
}

/// The tile built with `states`, as it goes up (without meshes: no GPU here).
fn ready(style: &CompiledStyle, states: Option<&StateTable>) -> ReadyTile {
    let bytes = tile();
    let mut buckets = Builder::new().build_with_states(&style.sources[0].build, &bytes, 14, 14.0, states).unwrap();
    let state = TileState::built(&mut buckets);
    ReadyTile {
        meshes: vec![Default::default()],
        layers: Vec::new(),
        symbols: Some(Arc::new(std::mem::take(&mut buckets.symbols))),
        data: Some(Arc::from(bytes)),
        eval_zoom: 14,
        build: next_build(),
        state,
    }
}

/// Records nothing: tiles here have no meshes.
struct NoGpu;

impl VertexWriter for NoGpu {
    fn write(&mut self, _: &TileMesh, _: u32, _: &[u8]) {}
}

/// The circle paint tile shows for feature `key`.
fn circle(tile: &ReadyTile, key: u64) -> CirclePaintVertex {
    let f = tile.state.features.iter().find(|f| f.feature.key == key).expect("listed");
    let Some(FeaturePaint::Circle(paint)) = FeaturePaint::read(f.feature.kind, &f.vertices) else { panic!() };
    paint
}

fn states(entries: &[(u64, serde_json::Value)]) -> SourceStates {
    let mut states = SourceStates::default();
    for (key, state) in entries {
        states.set(*key, state.as_object().unwrap().clone());
    }
    states
}

fn restyle_at(tile: &mut ReadyTile, style: &CompiledStyle, states: &SourceStates, keys: &[u64], now_ns: u64) -> bool {
    let keys: FxHashSet<u64> = keys.iter().copied().collect();
    let transition_ns = |_| 1000 * MS;
    let cx = Restyle {
        spec: &style.sources[0].build,
        states: &states.table,
        transition_ns: &transition_ns,
        now_ns,
        animate: true,
    };
    restyle(tile, Some(&keys), &cx, &mut NoGpu)
}

#[test]
fn a_change_fades_over_the_transition() {
    let style = style();
    let mut tile = ready(&style, None);
    let before = circle(&tile, 4);
    assert_eq!(before.color[0], [0, 0, 255, 255]);
    let states = states(&[(4, json!({ "big": true }))]);
    assert!(restyle_at(&mut tile, &style, &states, &[4], 0), "it fades");
    assert_eq!(circle(&tile, 4), before, "nothing has changed yet");

    assert!(advance(&mut tile, 500 * MS, &mut NoGpu));
    let halfway = circle(&tile, 4);
    assert!(halfway.radius[0] > before.radius[0] && halfway.color[0][0] > 0 && halfway.color[0][0] < 255);
    assert!(!advance(&mut tile, 1000 * MS, &mut NoGpu), "done");
    let after = circle(&tile, 4);
    assert_eq!(after.color[0], [255, 0, 0, 255]);
    assert!(!tile.state.is_fading());

    // Exactly what a tile built with the state shows; and feature 5 is as it was.
    let rebuilt = ready(&style, Some(&states.table));
    assert_eq!(after, circle(&rebuilt, 4));
    assert_eq!(circle(&tile, 5), circle(&rebuilt, 5));
}

#[test]
fn a_change_during_a_fade_starts_from_what_shows() {
    let style = style();
    let mut tile = ready(&style, None);
    let before = circle(&tile, 4);
    restyle_at(&mut tile, &style, &states(&[(4, json!({ "big": true }))]), &[4], 0);
    advance(&mut tile, 500 * MS, &mut NoGpu);
    let halfway = circle(&tile, 4);
    // Back again: it fades from halfway, not from the far end.
    assert!(restyle_at(&mut tile, &style, &SourceStates::default(), &[4], 500 * MS));
    advance(&mut tile, 500 * MS, &mut NoGpu);
    assert_eq!(circle(&tile, 4), halfway);
    advance(&mut tile, 1500 * MS, &mut NoGpu);
    assert_eq!(circle(&tile, 4), before);
    // Setting what it already shows starts nothing.
    assert!(!restyle_at(&mut tile, &style, &SourceStates::default(), &[4], 2000 * MS));
    assert!(!tile.state.is_fading());
}

#[test]
fn tiles_that_arrive_late_snap_to_the_state() {
    let style = style();
    let states = states(&[(5, json!({ "big": true }))]);
    let mut tile = ready(&style, None);
    let transition_ns = |_| 1000 * MS;
    let cx = Restyle {
        spec: &style.sources[0].build,
        states: &states.table,
        transition_ns: &transition_ns,
        now_ns: 0,
        animate: false,
    };
    assert!(!restyle(&mut tile, None, &cx, &mut NoGpu));
    assert_eq!(circle(&tile, 5), circle(&ready(&style, Some(&states.table)), 5));
}

#[test]
fn geojson_ids_and_labels() {
    let style = style();
    let mut tile = ready(&style, None);
    let cafe = feature_key(&FeatureId::from("cafe"));
    let states = states(&[(cafe, json!({ "on": true }))]);
    assert!(restyle_at(&mut tile, &style, &states, &[cafe], 0));
    advance(&mut tile, 1000 * MS, &mut NoGpu);
    let symbols = tile.symbols.clone().unwrap();
    let shown = tile.state.symbol_values.as_ref().expect("labels were touched");
    let color = |key: u64| {
        let symbol = symbols.symbols.iter().find(|s| s.id == Some(key)).expect("labelled");
        shown[symbol.values.unwrap() as usize].text_color.unwrap()[0]
    };
    assert_eq!(color(cafe), PaletteColor::Color(Color::from_rgba8(255, 0, 0, 255)));
    assert_eq!(color(4), PaletteColor::Color(Color::from_rgba8(0, 0, 0, 255)));
}

#[test]
fn states_are_merged_by_the_map_and_cleared_when_empty() {
    let mut states = SourceStates::default();
    states.set(7, json!({ "hover": true }).as_object().unwrap().clone());
    assert_eq!(states.generation, 1);
    assert_eq!(states.table[&7]["hover"], level_style::Value::Bool(true));
    states.set(7, serde_json::Map::new());
    assert!(states.table.is_empty() && states.json.is_empty());
    assert_eq!(states.generation, 2);
}
