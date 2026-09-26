//! Reading GeoJSON: features, their ids and properties, and their geometry, projected to Web Mercator.
//!
//! Reading is lenient where the intent is clear and never panics: a feature or geometry that can't be used is
//! skipped and counted, and the rest of the data still shows.
//!
//! - The top level may be a `FeatureCollection`, a `Feature` or a bare geometry. Anything else fails as a whole.
//! - A feature needs `"type": "Feature"` and a geometry. Its members of a `GeometryCollection` are read one by one.
//! - A position needs two finite numbers; more (an altitude) are ignored. Latitudes are clamped to Web Mercator's
//!   ±85.05°; longitudes may be anything finite.
//! - A line needs two positions and a ring three (it is closed if it isn't already).
//! - Property values that are `null` are dropped; numbers stay integers when they are whole numbers written without a
//!   fraction; arrays and objects become their JSON text.

use level_geo::{LngLat, MercatorPoint};
use rustc_hash::FxHashMap as HashMap;
use serde_json::Value;

use super::clip::{Part, Shape};
use super::id::{FeatureId, feature_key};
use super::simplify::{Pt, area, length, mark_importance};
use super::{GeoJsonError, GeoJsonOptions, TILE_DP};

/// How deeply geometry collections may nest.
const MAX_COLLECTION_DEPTH: u32 = 16;

/// A property value.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Prop {
    String(Box<str>),
    /// A whole number ≥ 0.
    UInt(u64),
    /// A negative whole number.
    SInt(i64),
    Double(f64),
    Bool(bool),
}

impl Prop {
    /// The value as JSON.
    pub fn to_json(&self) -> Value {
        match self {
            Prop::String(s) => Value::from(&**s),
            Prop::UInt(n) => Value::from(*n),
            Prop::SInt(n) => Value::from(*n),
            Prop::Double(n) => Value::from(*n),
            Prop::Bool(b) => Value::from(*b),
        }
    }
}

/// Every feature's id and properties, with keys and values stored once each.
#[derive(Debug, Default)]
pub(crate) struct Table {
    keys: Vec<Box<str>>,
    values: Vec<Prop>,
    /// Each feature's properties as (key, value) indices: feature `f`'s are `tags[tag_ends[f - 1]..tag_ends[f]]`.
    tags: Vec<[u32; 2]>,
    tag_ends: Vec<u32>,
    /// Each feature's key (see [`feature_key`]).
    ids: Vec<Option<u64>>,
    /// The ids behind hashed keys.
    hashed_ids: HashMap<u64, FeatureId>,
}

impl Table {
    /// The number of features.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// The key of feature `f`'s id.
    pub fn id(&self, f: u32) -> Option<u64> {
        self.ids.get(f as usize).copied().flatten()
    }

    /// The id with key `key`, as the data gave it.
    pub fn feature_id(&self, key: u64) -> FeatureId {
        self.hashed_ids.get(&key).cloned().unwrap_or(FeatureId::Unsigned(key))
    }

    /// Feature `f`'s properties, as indices into [`key`](Self::key) and [`value`](Self::value).
    pub fn tags(&self, f: u32) -> &[[u32; 2]] {
        let f = f as usize;
        let start = if f == 0 { 0 } else { self.tag_ends.get(f - 1).copied().unwrap_or(0) as usize };
        let end = self.tag_ends.get(f).copied().unwrap_or(0) as usize;
        self.tags.get(start..end).unwrap_or_default()
    }

    /// The key with index `k`.
    pub fn key(&self, k: u32) -> &str {
        self.keys.get(k as usize).map_or("", |k| k)
    }

    /// The value with index `v`.
    pub fn value(&self, v: u32) -> &Prop {
        &self.values[v as usize]
    }

    /// Feature `f`'s property `key`.
    pub fn property(&self, f: u32, key: &str) -> Option<&Prop> {
        self.tags(f).iter().find(|[k, _]| self.key(*k) == key).map(|&[_, v]| self.value(v))
    }

    /// Feature `f`'s properties as a JSON object.
    pub fn properties_json(&self, f: u32) -> serde_json::Map<String, Value> {
        self.tags(f).iter().map(|&[k, v]| (self.key(k).to_owned(), self.value(v).to_json())).collect()
    }
}

/// A point of a Point or MultiPoint geometry, projected, with `x` in the first world copy (`0 ≤ x < 1`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PointRec {
    pub x: f64,
    pub y: f64,
    /// Its position as the data gave it: `[longitude, latitude]`.
    pub lng_lat: [f64; 2],
    /// Its feature's number.
    pub feature: u32,
}

/// What reading found.
#[derive(Debug, Default)]
pub(crate) struct Parsed {
    pub table: Table,
    /// Lines and polygons, each shifted by whole worlds so that its westernmost point is in the first world copy.
    pub shapes: Vec<Shape>,
    /// Points, in feature order.
    pub points: Vec<PointRec>,
    /// Features and collection members that were skipped.
    pub skipped: usize,
    /// The first problem found, for the report.
    pub problem: Option<String>,
}

/// A feature's geometry, before the feature has a number.
enum Geom {
    /// Positions as `[longitude, latitude]`.
    Points(Vec<[f64; 2]>),
    Shape {
        polygon: bool,
        parts: Vec<Part>,
    },
}

/// Reads a GeoJSON document.
///
/// # Errors
/// When the top level isn't a GeoJSON object (a `FeatureCollection` without a `features` array, say).
pub(crate) fn parse(data: &Value, options: &GeoJsonOptions) -> Result<Parsed, GeoJsonError> {
    let mut reader = Reader::new(options);
    let not_geojson = |what: &str| GeoJsonError::NotGeoJson(what.to_owned());
    let object = data.as_object().ok_or_else(|| not_geojson("the data isn't a JSON object"))?;
    match object.get("type").and_then(Value::as_str) {
        Some("FeatureCollection") => {
            let features = object
                .get("features")
                .and_then(Value::as_array)
                .ok_or_else(|| not_geojson("a FeatureCollection needs a `features` array"))?;
            for (i, feature) in features.iter().enumerate() {
                reader.feature(feature, i);
            }
        }
        Some("Feature") => reader.feature(data, 0),
        Some(
            "Point" | "MultiPoint" | "LineString" | "MultiLineString" | "Polygon" | "MultiPolygon"
            | "GeometryCollection",
        ) => reader.bare_geometry(data),
        Some(other) => return Err(not_geojson(&format!("unknown type \"{other}\""))),
        None => return Err(not_geojson("the object has no `type`")),
    }
    Ok(reader.finish())
}

/// Reading state: the output, and the tables that store each key and value once.
struct Reader<'o> {
    options: &'o GeoJsonOptions,
    /// The squared simplification tolerance at the maximum zoom, in projected units.
    sq_tolerance: f64,
    out: Parsed,
    key_index: HashMap<Box<str>, u32>,
    string_index: HashMap<Box<str>, u32>,
    /// Other values by type and bits.
    scalar_index: HashMap<(u8, u64), u32>,
    /// Scratch for one feature's geometry.
    geoms: Vec<Geom>,
}

impl<'o> Reader<'o> {
    fn new(options: &'o GeoJsonOptions) -> Self {
        let tolerance = options.tolerance / (TILE_DP * f64::from(options.max_zoom).exp2());
        Self {
            options,
            sq_tolerance: tolerance * tolerance,
            out: Parsed::default(),
            key_index: HashMap::default(),
            string_index: HashMap::default(),
            scalar_index: HashMap::default(),
            geoms: Vec::new(),
        }
    }

    fn finish(self) -> Parsed {
        self.out
    }

    /// Counts a skipped feature or geometry, keeping the first problem.
    fn skip(&mut self, problem: impl FnOnce() -> String) {
        self.out.skipped += 1;
        if self.out.problem.is_none() {
            self.out.problem = Some(problem());
        }
    }

    /// Reads feature number `i` of the document.
    fn feature(&mut self, feature: &Value, i: usize) {
        let Some(object) = feature.as_object().filter(|o| o.get("type").and_then(Value::as_str) == Some("Feature"))
        else {
            return self.skip(|| format!("feature {i}: not a GeoJSON Feature"));
        };
        let skipped = self.out.skipped;
        self.geoms.clear();
        match object.get("geometry") {
            None | Some(Value::Null) => return self.skip(|| format!("feature {i}: no geometry")),
            Some(geometry) => {
                if let Err(problem) = self.geometry(geometry, 0) {
                    return self.skip(|| format!("feature {i}: {problem}"));
                }
            }
        }
        if self.geoms.is_empty() {
            if self.out.skipped == skipped {
                self.skip(|| format!("feature {i}: no geometry"));
            }
            return;
        }
        let properties = object.get("properties").and_then(Value::as_object);
        let id = match &self.options.promote_id {
            Some(key) => properties.and_then(|p| p.get(key)).and_then(FeatureId::from_json),
            None => object.get("id").and_then(FeatureId::from_json),
        };
        self.add_feature(id, properties);
    }

    /// Reads a document that is just a geometry: a feature with no id or properties.
    fn bare_geometry(&mut self, geometry: &Value) {
        self.geoms.clear();
        match self.geometry(geometry, 0) {
            Err(problem) => self.skip(|| problem.to_owned()),
            Ok(()) if self.geoms.is_empty() => {}
            Ok(()) => self.add_feature(None, None),
        }
    }

    /// Adds the feature whose geometry is in `geoms`.
    fn add_feature(&mut self, id: Option<FeatureId>, properties: Option<&serde_json::Map<String, Value>>) {
        let f = self.out.table.len() as u32;
        let key = id.map(|id| {
            let key = feature_key(&id);
            if !matches!(id, FeatureId::Unsigned(_)) {
                self.out.table.hashed_ids.insert(key, id);
            }
            key
        });
        self.out.table.ids.push(key);
        for (name, value) in properties.into_iter().flatten() {
            let Some(value) = self.value(value) else { continue };
            let key = self.key(name);
            self.out.table.tags.push([key, value]);
        }
        self.out.table.tag_ends.push(self.out.table.tags.len() as u32);
        for geom in self.geoms.drain(..) {
            match geom {
                Geom::Points(points) => self.out.points.extend(points.into_iter().map(|lng_lat| {
                    let [x, y] = project(lng_lat);
                    let x = x.rem_euclid(1.0);
                    PointRec { x: if x < 1.0 { x } else { 0.0 }, y, lng_lat, feature: f }
                })),
                Geom::Shape { polygon, parts } => {
                    let shape = Shape::new(f, polygon, parts);
                    // Into the first world copy, whole worlds at a time.
                    let shift = -shape.bbox[0].floor();
                    self.out.shapes.push(if shift == 0.0 { shape } else { shape.translated(shift) });
                }
            }
        }
    }

    fn key(&mut self, name: &str) -> u32 {
        if let Some(&k) = self.key_index.get(name) {
            return k;
        }
        let k = self.out.table.keys.len() as u32;
        self.out.table.keys.push(name.into());
        self.key_index.insert(name.into(), k);
        k
    }

    /// The index of a property value, or `None` for `null`.
    fn value(&mut self, value: &Value) -> Option<u32> {
        let prop = match value {
            Value::Null => return None,
            Value::Bool(b) => Prop::Bool(*b),
            Value::Number(n) => match (n.as_u64(), n.as_i64()) {
                (Some(n), _) => Prop::UInt(n),
                (None, Some(n)) => Prop::SInt(n),
                _ => Prop::Double(n.as_f64()?),
            },
            Value::String(s) => return Some(self.string(s)),
            Value::Array(_) | Value::Object(_) => return Some(self.string(&value.to_string())),
        };
        let scalar = match prop {
            Prop::Bool(b) => (0, u64::from(b)),
            Prop::UInt(n) => (1, n),
            Prop::SInt(n) => (2, n as u64),
            Prop::Double(n) => (3, n.to_bits()),
            Prop::String(_) => unreachable!("strings are indexed above"),
        };
        let values = &mut self.out.table.values;
        Some(*self.scalar_index.entry(scalar).or_insert_with(|| {
            values.push(prop);
            values.len() as u32 - 1
        }))
    }

    fn string(&mut self, s: &str) -> u32 {
        if let Some(&v) = self.string_index.get(s) {
            return v;
        }
        let v = self.out.table.values.len() as u32;
        self.out.table.values.push(Prop::String(s.into()));
        self.string_index.insert(s.into(), v);
        v
    }

    /// Reads a geometry into `geoms`.
    fn geometry(&mut self, geometry: &Value, depth: u32) -> Result<(), &'static str> {
        let object = geometry.as_object().ok_or("a geometry must be an object")?;
        let kind = object.get("type").and_then(Value::as_str).ok_or("a geometry needs a `type`")?;
        if kind == "GeometryCollection" {
            if depth >= MAX_COLLECTION_DEPTH {
                return Err("geometry collections are nested too deeply");
            }
            let members =
                object.get("geometries").and_then(Value::as_array).ok_or("a GeometryCollection needs `geometries`")?;
            for member in members {
                if let Err(problem) = self.geometry(member, depth + 1) {
                    self.skip(|| format!("a member of a GeometryCollection: {problem}"));
                }
            }
            return Ok(());
        }
        let coordinates = object.get("coordinates").ok_or("a geometry needs `coordinates`")?;
        let geom = match kind {
            "Point" => Geom::Points(vec![position(coordinates).ok_or("a Point needs a position")?]),
            "MultiPoint" => Geom::Points(
                array(coordinates)
                    .ok_or("a MultiPoint needs an array of positions")?
                    .iter()
                    .map(position)
                    .collect::<Option<_>>()
                    .ok_or("a MultiPoint has an invalid position")?,
            ),
            "LineString" => Geom::Shape { polygon: false, parts: vec![self.line(coordinates)?] },
            "MultiLineString" => Geom::Shape {
                polygon: false,
                parts: array(coordinates)
                    .ok_or("a MultiLineString needs an array of lines")?
                    .iter()
                    .map(|line| self.line(line))
                    .collect::<Result<_, _>>()?,
            },
            "Polygon" => {
                let mut parts = Vec::new();
                self.polygon(coordinates, &mut parts)?;
                Geom::Shape { polygon: true, parts }
            }
            "MultiPolygon" => {
                let mut parts = Vec::new();
                for polygon in array(coordinates).ok_or("a MultiPolygon needs an array of polygons")? {
                    self.polygon(polygon, &mut parts)?;
                }
                Geom::Shape { polygon: true, parts }
            }
            _ => return Err("unknown geometry type"),
        };
        let empty = match &geom {
            Geom::Points(points) => points.is_empty(),
            Geom::Shape { parts, .. } => parts.is_empty(),
        };
        if !empty {
            self.geoms.push(geom);
        }
        Ok(())
    }

    /// Reads a line, marking its points' importance.
    fn line(&self, coordinates: &Value) -> Result<Part, &'static str> {
        let mut points = self.positions(coordinates).ok_or("a line has an invalid position")?;
        if points.len() < 2 {
            return Err("a line needs at least two positions");
        }
        mark_importance(&mut points, self.sq_tolerance);
        Ok(Part { size: length(&points), points, exterior: false })
    }

    /// Reads a polygon's rings into `parts`: its exterior ring, then its holes.
    fn polygon(&self, coordinates: &Value, parts: &mut Vec<Part>) -> Result<(), &'static str> {
        let rings = array(coordinates).ok_or("a polygon needs an array of rings")?;
        for (i, ring) in rings.iter().enumerate() {
            let mut points = self.positions(ring).ok_or("a ring has an invalid position")?;
            if points.len() < 3 {
                return Err("a ring needs at least three positions");
            }
            let (first, last) = (points[0], points[points.len() - 1]);
            if (first.x, first.y) != (last.x, last.y) {
                points.push(first);
            }
            mark_importance(&mut points, self.sq_tolerance);
            parts.push(Part { size: area(&points), points, exterior: i == 0 });
        }
        Ok(())
    }

    /// Reads an array of positions, projected.
    fn positions(&self, coordinates: &Value) -> Option<Vec<Pt>> {
        array(coordinates)?.iter().map(|p| position(p).map(project).map(|[x, y]| Pt::new(x, y))).collect()
    }
}

fn array(value: &Value) -> Option<&Vec<Value>> {
    value.as_array()
}

/// A position: `[longitude, latitude]`, both finite.
fn position(value: &Value) -> Option<[f64; 2]> {
    let coordinates = value.as_array()?;
    let lng = coordinates.first()?.as_f64().filter(|v| v.is_finite())?;
    let lat = coordinates.get(1)?.as_f64().filter(|v| v.is_finite())?;
    Some([lng, lat])
}

/// Projects `[longitude, latitude]` to `[x, y]` in Web Mercator (`x` not wrapped).
fn project([lng, lat]: [f64; 2]) -> [f64; 2] {
    let p = MercatorPoint::from_lng_lat(LngLat::new(lng, lat));
    [p.x, p.y]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(data: Value) -> Parsed {
        parse(&data, &GeoJsonOptions::default()).unwrap()
    }

    #[test]
    fn top_level_objects() {
        let err = |data: Value| parse(&data, &GeoJsonOptions::default()).unwrap_err().to_string();
        assert_eq!(err(json!([1])), "not GeoJSON: the data isn't a JSON object");
        assert_eq!(
            err(json!({ "type": "FeatureCollection" })),
            "not GeoJSON: a FeatureCollection needs a `features` array"
        );
        assert_eq!(err(json!({ "type": "Topology" })), "not GeoJSON: unknown type \"Topology\"");
        assert_eq!(err(json!({})), "not GeoJSON: the object has no `type`");

        let bare = read(json!({ "type": "Point", "coordinates": [0, 0] }));
        assert_eq!((bare.table.len(), bare.points.len()), (1, 1));
        assert_eq!(bare.points[0], PointRec { x: 0.5, y: 0.5, lng_lat: [0.0, 0.0], feature: 0 });
        let single =
            read(json!({ "type": "Feature", "id": 3, "geometry": { "type": "Point", "coordinates": [0, 0] } }));
        assert_eq!(single.table.id(0), Some(3));
        let empty = read(json!({ "type": "FeatureCollection", "features": [] }));
        assert_eq!((empty.table.len(), empty.skipped), (0, 0));
    }

    #[test]
    fn bad_features_are_skipped_and_counted() {
        let parsed = read(json!({ "type": "FeatureCollection", "features": [
            { "type": "Feature", "geometry": { "type": "Point", "coordinates": [1, 2] } },
            "nonsense",
            { "type": "Feature", "geometry": null },
            { "type": "Feature", "geometry": { "type": "LineString", "coordinates": [[0, 0]] } },
            { "type": "Feature", "geometry": { "type": "Point", "coordinates": ["a", 1] } },
            { "type": "Feature", "geometry": { "type": "Point", "coordinates": [1] } },
            { "type": "Feature", "geometry": { "type": "Polygon", "coordinates": [[[0, 0], [1, 1]]] } },
            { "type": "Feature", "geometry": { "type": "Circle", "coordinates": [0, 0] } },
            { "type": "Feature", "geometry": { "type": "GeometryCollection", "geometries": [
                { "type": "Point", "coordinates": [3, 4] },
                { "type": "LineString", "coordinates": 7 },
                { "type": "LineString", "coordinates": [[0, 0], [1, 1]] },
            ] } },
            { "type": "Feature", "geometry": { "type": "GeometryCollection", "geometries": [] } },
            { "type": "Feature", "geometry": { "type": "MultiPoint", "coordinates": [] } },
        ] }));
        assert_eq!(parsed.table.len(), 2, "the point and the collection");
        assert_eq!(parsed.points.len(), 2);
        assert_eq!(parsed.shapes.len(), 1);
        assert_eq!(parsed.shapes[0].feature, 1);
        assert_eq!(parsed.skipped, 10);
        assert_eq!(parsed.problem.as_deref(), Some("feature 1: not a GeoJSON Feature"));
    }

    #[test]
    fn properties_and_ids() {
        let options = GeoJsonOptions { promote_id: Some("code".into()), ..GeoJsonOptions::default() };
        let data = json!({ "type": "FeatureCollection", "features": [
            { "type": "Feature", "id": 1, "geometry": { "type": "Point", "coordinates": [0, 0] },
              "properties": { "code": "A-1", "n": 2, "neg": -3, "f": 2.5, "b": true, "none": null,
                              "list": [1, "x"], "obj": { "k": 1 } } },
            { "type": "Feature", "id": 1, "geometry": { "type": "Point", "coordinates": [0, 0] },
              "properties": { "code": 7, "n": 2 } },
            { "type": "Feature", "geometry": { "type": "Point", "coordinates": [0, 0] } },
        ] });
        let parsed = parse(&data, &options).unwrap();
        let table = &parsed.table;
        let key = table.id(0).unwrap();
        assert_eq!(key, feature_key(&FeatureId::from("A-1")));
        assert_eq!(table.feature_id(key), FeatureId::from("A-1"));
        assert_eq!(table.id(1), Some(7), "the promoted property, not the GeoJSON id");
        assert_eq!(table.feature_id(7), FeatureId::Unsigned(7));
        assert_eq!(table.id(2), None);
        assert_eq!(table.property(0, "n"), Some(&Prop::UInt(2)));
        assert_eq!(table.property(0, "neg"), Some(&Prop::SInt(-3)));
        assert_eq!(table.property(0, "f"), Some(&Prop::Double(2.5)));
        assert_eq!(table.property(0, "b"), Some(&Prop::Bool(true)));
        assert_eq!(table.property(0, "none"), None);
        assert_eq!(table.property(0, "list"), Some(&Prop::String("[1,\"x\"]".into())));
        assert_eq!(table.property(0, "obj"), Some(&Prop::String("{\"k\":1}".into())));
        assert_eq!(table.property(0, "code"), Some(&Prop::String("A-1".into())), "promoted ids stay properties");
        // Stored once each.
        let n = |f: u32| table.tags(f).iter().copied().find(|&[k, _]| table.key(k) == "n");
        assert_eq!(n(0), n(1), "\"n\": 2 in both");
        assert_eq!(table.keys.len(), 7, "null values add no key");
        assert!(table.tags(2).is_empty());
        assert_eq!(table.properties_json(1), json!({ "code": 7, "n": 2 }).as_object().unwrap().clone());
    }

    #[test]
    fn geometry_is_projected_simplified_and_in_the_first_world() {
        let parsed = read(json!({ "type": "FeatureCollection", "features": [
            { "type": "Feature", "geometry": { "type": "MultiPoint", "coordinates": [[180, 0], [-540, 0], [0, 89.9]] } },
            { "type": "Feature", "geometry": { "type": "LineString", "coordinates": [[170, 0], [190, 0]] } },
            { "type": "Feature", "geometry": { "type": "LineString", "coordinates": [[-190, 0], [-170, 10], [-150, 0]] } },
            { "type": "Feature", "geometry": { "type": "Polygon", "coordinates": [
                [[0, 0], [10, 0], [10, 10], [0, 10]],
                [[2, 2], [4, 2], [4, 4], [2, 2]],
            ] } },
        ] }));
        let xs: Vec<f64> = parsed.points.iter().map(|p| p.x).collect();
        assert_eq!(xs, [0.0, 0.0, 0.5], "wrapped into 0 ≤ x < 1");
        assert_eq!(parsed.points[1].lng_lat, [-540.0, 0.0], "as given");
        assert!((parsed.points[2].y - 0.0).abs() < 1e-9, "latitudes clamp to Mercator's");
        let line = &parsed.shapes[0];
        assert!((line.bbox[0] - 350.0 / 360.0).abs() < 1e-12 && (line.bbox[2] - 370.0 / 360.0).abs() < 1e-12);
        let shifted = &parsed.shapes[1];
        assert!((shifted.bbox[0] - 350.0 / 360.0).abs() < 1e-12, "moved east by a world: {:?}", shifted.bbox);
        assert!(shifted.parts[0].points[1].importance > 0.0, "the bend is kept at the finest tolerance");
        let polygon = &parsed.shapes[2];
        assert!(polygon.polygon);
        assert_eq!(polygon.parts.len(), 2);
        assert!(polygon.parts[0].exterior && !polygon.parts[1].exterior);
        assert_eq!(polygon.parts[0].points.len(), 5, "closed");
        assert_eq!(polygon.parts[1].points.len(), 4, "already closed");
        assert!(polygon.parts[0].size > polygon.parts[1].size);
        assert!((parsed.shapes[0].parts[0].size - 20.0 / 360.0).abs() < 1e-12, "a line's size is its length");
    }

    #[test]
    fn deep_collections_are_refused() {
        let mut geometry = json!({ "type": "Point", "coordinates": [0, 0] });
        for _ in 0..40 {
            geometry = json!({ "type": "GeometryCollection", "geometries": [geometry] });
        }
        let parsed = read(json!({ "type": "Feature", "geometry": geometry }));
        assert_eq!(parsed.table.len(), 0);
        assert!(parsed.skipped >= 1);
    }
}
