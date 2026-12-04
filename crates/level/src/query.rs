//! Rendered-feature queries (`docs/PLAN.md` §4.8 "Queries and events"): the features a map draws at a point or in a
//! box, from [`Map::query_rendered_features`](crate::Map::query_rendered_features), and under a tap, in
//! [`MapTap::features`](crate::MapTap::features).
//!
//! Fills, lines and circles are found in the tiles drawn now: each keeps the data it was built from, and a query reads
//! the features again and tests their geometry as the layer draws it (its filter, width, offset, radius). Labels and
//! icons are found where they're placed and shown.

use level_geo::DVec2;
pub use level_style::GeometryType;

/// Where a query looks, in logical px from the map's top-left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum QueryRegion {
    /// Within `radius` of `position`: a tap, with a finger's slop.
    Point {
        /// The point.
        position: DVec2,
        /// How far from it counts, px.
        radius: f64,
    },
    /// A box on screen.
    Box {
        /// The top-left corner.
        min: DVec2,
        /// The bottom-right corner.
        max: DVec2,
    },
}

impl QueryRegion {
    /// A point, with no slop.
    pub fn point(position: DVec2) -> Self {
        QueryRegion::Point { position, radius: 0.0 }
    }

    /// Whether it touches the box from `min` to `max` (px).
    pub(crate) fn touches_box(&self, min: [f32; 2], max: [f32; 2]) -> bool {
        let (min, max) =
            (DVec2::new(f64::from(min[0]), f64::from(min[1])), DVec2::new(f64::from(max[0]), f64::from(max[1])));
        match *self {
            QueryRegion::Point { position, radius } => position.clamp(min, max).distance(position) <= radius,
            QueryRegion::Box { min: a, max: b } => a.x <= max.x && b.x >= min.x && a.y <= max.y && b.y >= min.y,
        }
    }

    /// Whether it touches the circle at `center` of `radius` (px).
    pub(crate) fn touches_circle(&self, center: [f32; 2], radius: f32) -> bool {
        let center = DVec2::new(f64::from(center[0]), f64::from(center[1]));
        let radius = f64::from(radius);
        match *self {
            QueryRegion::Point { position, radius: slop } => position.distance(center) <= radius + slop,
            QueryRegion::Box { min, max } => center.clamp(min, max).distance(center) <= radius,
        }
    }
}

/// A feature of a layer with an `accessibility` label, as a map shows it (see
/// [`Event::AccessibleFeatures`](crate::Event::AccessibleFeatures)).
#[derive(Clone, Debug, PartialEq)]
pub struct AccessibleFeature {
    /// The layer's `accessibility.label` for it, with its properties and state.
    pub label: String,
    /// Where it's shown, logical px from the map's top-left: `[left, top, right, bottom]`, within the map's view.
    pub rect: [f64; 4],
    /// The feature.
    pub feature: RenderedFeature,
}

/// A feature a map draws.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderedFeature {
    /// The id of the style layer that draws it.
    pub layer: String,
    /// Its source's id.
    pub source: String,
    /// Its tile layer, for vector sources.
    pub source_layer: Option<String>,
    /// Its id: a vector tile feature's number, or a GeoJSON feature's `id` (or `promote_id` property), as in the data.
    pub id: Option<serde_json::Value>,
    /// Its geometry's type.
    pub geometry: GeometryType,
    /// Its properties.
    pub properties: serde_json::Map<String, serde_json::Value>,
    /// Its feature state ([`Map::set_feature_state`](crate::Map::set_feature_state)); empty when it has none.
    pub state: serde_json::Map<String, serde_json::Value>,
}

impl RenderedFeature {
    /// As JSON: `{"layer", "source", "source_layer", "id", "geometry", "properties", "state"}` (`source_layer` and
    /// `id` null when it has none; `geometry` is `"point"`, `"line"` or `"polygon"`).
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "layer": self.layer,
            "source": self.source,
            "source_layer": self.source_layer,
            "id": self.id,
            "geometry": self.geometry.as_str(),
            "properties": self.properties,
            "state": self.state,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_touch_boxes_and_circles() {
        let tap = QueryRegion::Point { position: DVec2::new(10.0, 10.0), radius: 5.0 };
        assert!(tap.touches_box([12.0, 0.0], [20.0, 20.0]));
        assert!(tap.touches_box([13.0, 13.0], [20.0, 20.0]), "a corner 4.2 px away");
        assert!(!tap.touches_box([14.0, 14.0], [20.0, 20.0]), "a corner 5.7 px away");
        assert!(QueryRegion::point(DVec2::new(1.0, 1.0)).touches_box([0.0, 0.0], [2.0, 2.0]), "inside");
        assert!(tap.touches_circle([20.0, 10.0], 5.0));
        assert!(!tap.touches_circle([21.0, 10.0], 5.0));
        let area = QueryRegion::Box { min: DVec2::new(0.0, 0.0), max: DVec2::new(10.0, 10.0) };
        assert!(area.touches_box([10.0, 10.0], [20.0, 20.0]), "touching corners");
        assert!(!area.touches_box([10.5, 0.0], [20.0, 20.0]));
        assert!(area.touches_circle([13.0, 5.0], 3.0));
        assert!(!area.touches_circle([13.0, 13.0], 4.0), "4.2 px from the corner");
    }

    #[test]
    fn features_as_json() {
        let feature = RenderedFeature {
            layer: "poi".into(),
            source: "base".into(),
            source_layer: Some("poi".into()),
            id: Some(7.into()),
            geometry: GeometryType::Point,
            properties: serde_json::json!({ "name": "Café" }).as_object().unwrap().clone(),
            state: serde_json::json!({ "selected": true }).as_object().unwrap().clone(),
        };
        assert_eq!(
            feature.to_json(),
            serde_json::json!({ "layer": "poi", "source": "base", "source_layer": "poi", "id": 7, "geometry": "point",
                "properties": { "name": "Café" }, "state": { "selected": true } })
        );
    }
}
