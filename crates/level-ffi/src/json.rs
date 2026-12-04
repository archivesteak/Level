//! Events as JSON objects: the one encoding the C API and JNI share, so the Kotlin and Swift SDKs read the same thing.
//!
//! Every event has a `type`, and map events a `map` (the id from `lvl_map_id`):
//!
//! | `type` | Other fields |
//! |---|---|
//! | `gpu_ready` | `backend`, `adapter` |
//! | `failed` | `message` |
//! | `first_frame` | `map` |
//! | `camera_changed` | `map`, `reason`: `gesture`, `animation` or `api` |
//! | `camera_idle` | `map` |
//! | `click`, `long_press` | `map`, `x`, `y` (logical px), `lng`, `lat` unless above the horizon, and `features`: the interactive layers' features there, topmost first (each as `lvl_map_query_point` gives them) |
//! | `marker_click` | `map`, `marker` (the id from `lvl_map_add_marker`) |
//! | `source_error` | `map`, `source` (the source's id), `message` |
//! | `frame_wanted` | `map`: a host-paced map needs a frame (`lvl_map_set_host_paced`) |
//! | `attributions_changed` | `map`, `attributions`: an array of strings, which may hold HTML links (`lvl_map_attributions`) |
//! | `accessible_features` | `map`, `features`: what the map shows of its layers with an `accessibility` label, as of it coming to rest, topmost first; each `{ "label", "rect": [left, top, right, bottom] (logical px), "feature" }`, the feature as `lvl_map_query_point` gives it |

use level::{AccessibleFeature, ChangeReason, Event, FeatureId, MapTap, RenderedFeature, StateJson};
use serde_json::{Value, json};

/// A feature id from JSON text: a number (`42`) or a string (`"cafe"`), as the feature's `id` is in its data.
pub(crate) fn feature_id(json: &str) -> Result<FeatureId, String> {
    let value: Value = serde_json::from_str(json).map_err(|e| format!("the feature id isn't JSON ({e}): {json}"))?;
    FeatureId::from_json(&value).ok_or_else(|| format!("a feature id is a number or a string, not {value}"))
}

/// A feature state from JSON text: an object of keys and values.
pub(crate) fn state_object(json: &str) -> Result<StateJson, String> {
    match serde_json::from_str(json) {
        Ok(Value::Object(state)) => Ok(state),
        Ok(other) => Err(format!("a feature state is a JSON object, not {other}")),
        Err(e) => Err(format!("the feature state isn't JSON ({e}): {json}")),
    }
}

/// `features` as a JSON array (see [`RenderedFeature::to_json`]).
pub(crate) fn features(features: &[RenderedFeature]) -> String {
    Value::Array(features.iter().map(RenderedFeature::to_json).collect()).to_string()
}

/// `event` as a JSON object.
pub(crate) fn event(event: &Event) -> String {
    let value = match event {
        Event::GpuReady { backend, adapter, fallback } => {
            json!({ "type": "gpu_ready", "backend": backend, "adapter": adapter, "fallback": fallback })
        }
        Event::Failed { message } => json!({ "type": "failed", "message": message }),
        Event::FirstFrame(map) => json!({ "type": "first_frame", "map": map.0 }),
        Event::CameraChanged { map, reason } => {
            json!({ "type": "camera_changed", "map": map.0, "reason": reason_name(*reason) })
        }
        Event::CameraIdle(map) => json!({ "type": "camera_idle", "map": map.0 }),
        Event::Click(tap) => tap_json("click", tap),
        Event::LongPress(tap) => tap_json("long_press", tap),
        Event::MarkerClick { map, marker } => json!({ "type": "marker_click", "map": map.0, "marker": marker.0 }),
        Event::FrameWanted(map) => json!({ "type": "frame_wanted", "map": map.0 }),
        Event::SourceError { map, source, message } => {
            json!({ "type": "source_error", "map": map.0, "source": source, "message": message })
        }
        Event::AttributionsChanged { map, attributions } => {
            json!({ "type": "attributions_changed", "map": map.0, "attributions": attributions })
        }
        Event::AccessibleFeatures { map, features } => {
            let features: Vec<Value> = features.iter().map(accessible_feature).collect();
            json!({ "type": "accessible_features", "map": map.0, "features": features })
        }
    };
    value.to_string()
}

fn accessible_feature(feature: &AccessibleFeature) -> Value {
    json!({ "label": feature.label, "rect": feature.rect, "feature": feature.feature.to_json() })
}

fn reason_name(reason: ChangeReason) -> &'static str {
    match reason {
        ChangeReason::Gesture => "gesture",
        ChangeReason::Animation => "animation",
        ChangeReason::Api => "api",
    }
}

fn tap_json(kind: &str, tap: &MapTap) -> Value {
    let features: Vec<Value> = tap.features.iter().map(RenderedFeature::to_json).collect();
    let mut value =
        json!({ "type": kind, "map": tap.map.0, "x": tap.position.x, "y": tap.position.y, "features": features });
    if let Some(point) = tap.coordinate {
        value["lng"] = json!(point.lng);
        value["lat"] = json!(point.lat);
    }
    value
}

#[cfg(test)]
mod tests {
    use level::{DVec2, LngLat, MapId};

    use super::*;

    fn parsed(e: &Event) -> Value {
        serde_json::from_str(&event(e)).expect("valid JSON")
    }

    #[test]
    fn every_event_is_a_json_object_with_a_type() {
        let feature = RenderedFeature {
            layer: "poi".into(),
            source: "base".into(),
            source_layer: Some("poi".into()),
            id: Some(7.into()),
            geometry: level::query::GeometryType::Point,
            properties: serde_json::Map::new(),
            state: serde_json::Map::new(),
        };
        let tap = MapTap {
            map: MapId(3),
            position: DVec2::new(10.5, 20.0),
            coordinate: Some(LngLat::new(-122.5, 45.5)),
            features: vec![feature],
        };
        let events = [
            Event::GpuReady { backend: "Vulkan".into(), adapter: "Mali \"G715\"\t".into(), fallback: None },
            Event::GpuReady {
                backend: "Gl".into(),
                adapter: "PowerVR B-Series BXM-8-256".into(),
                fallback: Some("Level doesn't use Vulkan on PowerVR B-Series GPUs (before the CXT)".into()),
            },
            Event::Failed { message: "no GPU".into() },
            Event::FirstFrame(MapId(3)),
            Event::CameraChanged { map: MapId(3), reason: ChangeReason::Gesture },
            Event::CameraIdle(MapId(3)),
            Event::Click(tap.clone()),
            Event::LongPress(MapTap { coordinate: None, ..tap.clone() }),
            Event::SourceError { map: MapId(3), source: "places".into(), message: "bad GeoJSON".into() },
            Event::AttributionsChanged {
                map: MapId(3),
                attributions: vec!["© <a href=\"https://osm.org\">OSM</a>".into()],
            },
            Event::AccessibleFeatures {
                map: MapId(3),
                features: vec![AccessibleFeature {
                    label: "Café".into(),
                    rect: [1.0, 2.0, 30.5, 40.0],
                    feature: tap.features[0].clone(),
                }],
            },
        ];
        let types: Vec<Value> = events.iter().map(|e| parsed(e)["type"].clone()).collect();
        assert_eq!(
            types,
            [
                "gpu_ready",
                "gpu_ready",
                "failed",
                "first_frame",
                "camera_changed",
                "camera_idle",
                "click",
                "long_press",
                "source_error",
                "attributions_changed",
                "accessible_features"
            ]
            .map(Value::from)
        );
        assert_eq!(
            (parsed(&events[8])["source"].as_str(), parsed(&events[8])["message"].as_str()),
            (Some("places"), Some("bad GeoJSON"))
        );
        assert_eq!(parsed(&events[0])["adapter"], "Mali \"G715\"\t", "escaped, not mangled");
        assert!(parsed(&events[0])["fallback"].is_null(), "Vulkan started: no fallback");
        assert_eq!(
            parsed(&events[1])["fallback"],
            "Level doesn't use Vulkan on PowerVR B-Series GPUs (before the CXT)"
        );
        assert_eq!(parsed(&events[4])["reason"], "gesture");
        let click = parsed(&events[6]);
        assert_eq!(
            (click["map"].as_u64(), click["x"].as_f64(), click["lat"].as_f64()),
            (Some(3), Some(10.5), Some(45.5))
        );
        assert!(parsed(&events[7]).get("lng").is_none(), "above the horizon: no coordinate");
        assert_eq!(
            (click["features"][0]["layer"].as_str(), click["features"][0]["id"].as_u64()),
            (Some("poi"), Some(7)),
            "the tap's features"
        );
        assert_eq!(parsed(&events[9])["attributions"][0], "© <a href=\"https://osm.org\">OSM</a>");
        let accessible = &parsed(&events[10])["features"][0];
        assert_eq!(
            (accessible["label"].as_str(), accessible["rect"][2].as_f64(), accessible["feature"]["id"].as_u64()),
            (Some("Café"), Some(30.5), Some(7))
        );
    }
}
