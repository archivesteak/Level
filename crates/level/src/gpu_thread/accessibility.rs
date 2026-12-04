//! Accessibility hooks (`docs/PLAN.md` §4.8): the features of layers with an `accessibility` label that a map shows,
//! with where they are on screen, so the SDKs can offer each to a screen reader.

use std::collections::BTreeMap;

use level_core::symbol::{SymbolResources, lock_atlas};
use level_geo::DVec2;
use level_style::{EvalContext, Palette, Property, SimpleFeature, Value};

use super::MapState;
use super::query::query_drawn;
use crate::engine::{Event, MapId, Shared};
use crate::query::{AccessibleFeature, QueryRegion, RenderedFeature};

/// At most this many features are reported: more is no use to a screen reader user, and each is a node in the host's
/// accessibility tree.
pub const MAX_ACCESSIBLE_FEATURES: usize = 256;

/// Tells the host what map `map` shows of its accessible layers when that changed, once the map is at rest: a frame
/// is drawn only when something changed, so a frame marks the list as due, and it is worked out when the camera is
/// still, labels are placed and nothing waits to upload. (A map without a surface draws only for snapshots.)
pub(super) fn report(shared: &Shared, map: MapId, state: &mut MapState, resources: &SymbolResources, now_ns: u64) {
    if state.dirty || state.moving || state.symbols_settling {
        state.accessible_due = true;
    }
    let resting = !(state.moving || state.gesture_active || state.animating || state.symbols_settling);
    if !state.accessible_due || !resting {
        return;
    }
    state.accessible_due = false;
    let features = accessible_features(state, resources, now_ns);
    if features != state.accessible {
        state.accessible.clone_from(&features);
        shared.push_event(Event::AccessibleFeatures { map, features });
    }
}

/// The features of `state`'s accessible layers it shows now, topmost layer first, each with its label and where it is
/// (within the view, below the horizon). Features whose label is blank are left out.
fn accessible_features(state: &MapState, resources: &SymbolResources, now_ns: u64) -> Vec<AccessibleFeature> {
    let Some(style) = &state.style else { return Vec::new() };
    let document = style.style.document();
    if !document.layers().iter().any(|layer| layer.accessibility.is_some()) {
        return Vec::new();
    }
    let viewport = state.transform.viewport();
    let (width, height) = (viewport.width, viewport.height);
    let top = state.transform.horizon_cutoff_y().unwrap_or(0.0);
    if !(width > 0.0 && height > top) {
        return Vec::new();
    }
    let region = QueryRegion::Box { min: DVec2::new(0.0, top), max: DVec2::new(width, height) };
    let found =
        query_drawn(state, &lock_atlas(&resources.icons), &region, now_ns, &|layer| layer.accessibility.is_some());
    let zoom = state.transform.camera().zoom;
    let mut out = Vec::new();
    for (feature, rect) in found {
        let rect = [rect[0].max(0.0), rect[1].max(top), rect[2].min(width), rect[3].min(height)];
        // Off screen, or above the horizon (and not NaN).
        if !(rect[0] < rect[2] && rect[1] < rect[3]) {
            continue;
        }
        let Some(accessibility) = document.layer(&feature.layer).and_then(|layer| layer.accessibility.as_ref()) else {
            continue;
        };
        let label = label(&accessibility.label, &feature, zoom, &state.palette);
        if label.trim().is_empty() {
            continue;
        }
        out.push(AccessibleFeature { label, rect, feature });
        if out.len() == MAX_ACCESSIBLE_FEATURES {
            break;
        }
    }
    out
}

/// `label` for `feature`, with its properties and state, at `zoom`.
fn label(label: &Property<String>, feature: &RenderedFeature, zoom: f64, palette: &Palette) -> String {
    let mut access = SimpleFeature::new(feature.geometry);
    access.id = feature.id.as_ref().map(Value::from);
    for (key, value) in &feature.properties {
        access.set(key.clone(), Value::from(value));
    }
    let state: BTreeMap<String, Value<'static>> =
        feature.state.iter().map(|(key, value)| (key.clone(), Value::from(value))).collect();
    let cx = EvalContext::new(palette).with_zoom(zoom).with_feature(&access).with_state(&state);
    label.eval(&cx)
}
