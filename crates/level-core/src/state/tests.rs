use std::sync::Arc;

use level_mvt::{GeomType, LayerWriter, TileWriter, Value as MvtValue};
use level_style::{Style, Value};

use super::*;
use crate::bucket::{BuildSpec, Builder, TileBuckets};

/// A tile with, in layer `shapes`: two squares (ids 1 and 2, the second with no id), a road (id 3) and two points
/// (ids 4 and 5).
fn tile() -> Vec<u8> {
    let mut layer = LayerWriter::new("shapes");
    let mut square = |id: Option<u64>, x: i32| {
        let mut f = layer.feature(GeomType::Polygon);
        if let Some(id) = id {
            f.set_id(id);
        }
        f.ring(&[[x, 1000], [x + 500, 1000], [x + 500, 1500], [x, 1500]], true);
        f.finish();
    };
    square(Some(1), 1000);
    square(None, 2000);
    let mut road = layer.feature(GeomType::LineString);
    road.set_id(3);
    road.line(&[[0, 3000], [4096, 3000]]);
    road.finish();
    for (id, x) in [(4, 1000), (5, 3000)] {
        let mut point = layer.feature(GeomType::Point);
        point.set_id(id);
        point.property("rank", MvtValue::UInt(id));
        point.points(&[[x, 3500]]);
        point.finish();
    }
    let mut tile = TileWriter::new();
    tile.push_layer(&layer);
    tile.finish()
}

fn style() -> Style {
    Style::from_jsonc(
        r##"{
          "version": 1,
          "sources": { "base": { "type": "vector", "tiles": ["https://t/{z}/{x}/{y}.pbf"] } },
          "layers": [
            { "id": "squares", "type": "fill", "source": "base", "source_layer": "shapes",
              "color": "state.selected ? #ff0000 : #0000ff", "outline_color": "#000000" },
            { "id": "roads", "type": "line", "source": "base", "source_layer": "shapes",
              "width": "state.hover ? 8 : 2" },
            { "id": "dots", "type": "circle", "source": "base", "source_layer": "shapes",
              "radius": "state.big ? 10 : rank", "color": "#00ff00" },
            { "id": "plain", "type": "circle", "source": "base", "source_layer": "shapes", "radius": 3 }
          ]
        }"##,
    )
    .unwrap()
}

fn spec() -> BuildSpec {
    BuildSpec::for_source(&style(), "base", Arc::new(Palette::new()))
}

fn build(states: Option<&StateTable>) -> TileBuckets {
    Builder::new().build_with_states(&spec(), &tile(), 14, 14.0, states).unwrap()
}

fn state(key: &str, value: Value<'static>) -> FeatureState {
    FeatureState::from([(key.to_string(), value)])
}

/// The features listed, as (layer, part, id).
fn listed(b: &TileBuckets) -> Vec<(u32, Part, u64)> {
    b.state.iter().map(|f| (f.layer, f.part, f.key)).collect()
}

fn vertex_bytes(b: &TileBuckets, f: &StateFeature) -> Vec<u8> {
    let range = f.vertices.start as usize..f.vertices.end as usize;
    match f.kind {
        MeshKind::FillPaint => bytemuck::cast_slice(&b.fill_paint.vertices[range]).to_vec(),
        MeshKind::LinePaint => bytemuck::cast_slice(&b.line_paint.vertices[range]).to_vec(),
        MeshKind::CirclePaint => bytemuck::cast_slice(&b.circle_paint.vertices[range]).to_vec(),
        _ => unreachable!(),
    }
}

#[test]
fn features_with_ids_of_layers_reading_state_are_listed() {
    let b = build(None);
    // The square without an id can't have state; the plain circles don't read it; the outline has no per-feature
    // paint. Each feature is listed once per layer part it draws in (the line layer outlines the square too).
    let wanted =
        [(0, Part::Fill, 1), (1, Part::Line, 1), (1, Part::Line, 3), (2, Part::Circle, 4), (2, Part::Circle, 5)];
    assert_eq!(listed(&b), wanted);
    for f in &b.state {
        assert!(!f.vertices.is_empty());
    }
}

#[test]
fn tiles_are_built_with_the_state_of_the_moment() {
    let mut states = StateTable::default();
    states.insert(1, state("selected", Value::Bool(true)));
    states.insert(5, state("big", Value::Bool(true)));
    let plain = build(None);
    let stated = build(Some(&states));
    let paint = |b: &TileBuckets, key| {
        let f = b.state.iter().find(|f| f.key == key).unwrap();
        FeaturePaint::read(f.kind, &vertex_bytes(b, f)).unwrap()
    };
    let FeaturePaint::Fill(square) = paint(&stated, 1) else { panic!() };
    assert_eq!(square.color[0], [255, 0, 0, 255]);
    let FeaturePaint::Fill(square) = paint(&plain, 1) else { panic!() };
    assert_eq!(square.color[0], [0, 0, 255, 255]);
    let (FeaturePaint::Circle(big), FeaturePaint::Circle(small)) = (paint(&stated, 5), paint(&stated, 4)) else {
        panic!()
    };
    assert!(big.radius[0] > small.radius[0]);
}

#[test]
fn a_state_change_repaints_exactly_what_a_rebuild_would() {
    let plain = build(None);
    let mut states = StateTable::default();
    states.insert(1, state("selected", Value::Bool(true)));
    states.insert(3, state("hover", Value::Bool(true)));
    states.insert(4, state("big", Value::Bool(true)));
    let rebuilt = build(Some(&states));
    let spec = spec();
    let bytes = tile();
    for (f, wanted) in plain.state.iter().zip(&rebuilt.state) {
        let layer = spec.layers.iter().find(|l| l.layer == f.layer).unwrap();
        let paint = with_tile_feature(&bytes, &layer.source_layer, f.feature, |feature| {
            layer.feature_paint(f.part, feature, states.get(&f.key).map(|s| s as &dyn StateAccess), 14.0, &spec.palette)
        })
        .flatten()
        .unwrap();
        let mut vertices = vertex_bytes(&plain, f);
        paint.write(&mut vertices);
        assert_eq!(vertices, vertex_bytes(&rebuilt, wanted), "layer {} feature {}", f.layer, f.key);
    }
}

#[test]
fn paint_blends_and_tokens_switch_halfway() {
    let a = FeaturePaint::Line(LinePaintVertex {
        color: [[0, 0, 0, 255]; 2],
        token: [0, 1],
        width: [100, 100],
        ..LinePaintVertex::default()
    });
    let b = FeaturePaint::Line(LinePaintVertex {
        color: [[200, 100, 0, 255]; 2],
        token: [0, 2],
        width: [300, 300],
        ..LinePaintVertex::default()
    });
    let FeaturePaint::Line(quarter) = a.lerp(&b, 0.25) else { panic!() };
    assert_eq!(quarter.color[0], [50, 25, 0, 255]);
    assert_eq!(quarter.width, [150, 150]);
    // The upper stop changes slot: it keeps the old one until halfway.
    assert_eq!((quarter.color[1], quarter.token[1]), ([0, 0, 0, 255], 1));
    let FeaturePaint::Line(late) = a.lerp(&b, 0.75) else { panic!() };
    assert_eq!((late.color[1], late.token[1]), ([200, 100, 0, 255], 2));
    assert_eq!(a.lerp(&b, 1.0), b);
    assert_eq!(a.lerp(&b, 0.0), a);
}
