//! GeoJSON sources: tiling GeoJSON into vector tiles on the device, and clustering its points
//! (`docs/STYLE.md` §3.2, `docs/PLAN.md` §4.7).
//!
//! A [`GeoJsonIndex`] is built once from the data, then cuts any tile from it as MVT bytes, which go through the same
//! tile build as a vector source's tiles. Everything here is pure: build the index on a worker, share it in an `Arc`
//! (it is `Send + Sync`), and cut tiles on any number of workers at once.
//!
//! # Tiling
//!
//! Tiles are cut the way geojson-vt does it, implemented here from first principles:
//!
//! 1. **Project.** Positions go to Web Mercator (0..1), and each line and polygon into the first world copy.
//! 2. **Simplify.** Douglas–Peucker runs once per line and ring, recording each point's importance, so simplifying for
//!    a zoom level is a filter (see `simplify`). The tolerance is `tolerance` dp at each zoom. Lines shorter and rings
//!    smaller than the tolerance are dropped. The maximum zoom isn't simplified at all.
//! 3. **Clip.** A tile's lines and polygons are clipped from its parent's to the tile plus `buffer` dp on each side
//!    (a tile is 512 dp wide), and near the antimeridian from the neighbouring world copies as well. Tiles are cut
//!    lazily: see `tiler`.
//!
//! Points skip all that: they are kept in a k-d tree and a tile takes those in its area and buffer.
//!
//! Each tile has **one layer, named `""`** (style layers on GeoJSON sources have no `source_layer`), with extent
//! [`EXTENT`]. Features keep the data's order, their properties (strings, numbers, bools; `null` dropped; arrays and
//! objects as JSON text) and their id's key ([`feature_key`]). A MultiPoint, MultiLineString or MultiPolygon is one
//! feature; a GeometryCollection is one feature per geometry type in it.
//!
//! # Clustering
//!
//! With [`ClusterOptions`], points are clustered supercluster-style (see `cluster`): tiles at a zoom up to the
//! clustering's maximum show clusters of two or more points within the radius, and the points left alone. A cluster
//! is a point feature with the properties `cluster` (`true`), `cluster_id`, `point_count`, `point_count_abbreviated`
//! and the aggregated [`ClusterAggregate`]s. Lines and polygons aren't clustered. [`GeoJsonIndex::expansion_zoom`],
//! [`children`](GeoJsonIndex::children) and [`leaves`](GeoJsonIndex::leaves) take clusters apart.
//!
//! ```
//! use level_core::geojson::{GeoJsonIndex, GeoJsonOptions};
//! use level_mvt::{GeomType, Tile};
//!
//! let data = serde_json::json!({
//!   "type": "FeatureCollection",
//!   "features": [{ "type": "Feature", "id": 7, "properties": { "name": "Pioneer Square" },
//!                  "geometry": { "type": "Point", "coordinates": [-122.679, 45.519] } }]
//! });
//! let index = GeoJsonIndex::new(&data, &GeoJsonOptions::default())?;
//! let bytes = index.tile(10, 163, 366).expect("the point is in this tile");
//! let tile = Tile::parse(&bytes)?;
//! let layer = tile.layer("")?.expect("one layer, named \"\"");
//! let feature = layer.features().next().expect("one feature")?;
//! assert_eq!((feature.id(), feature.geom_type()), (Some(7), GeomType::Point));
//! assert!(index.tile(10, 0, 0).is_none(), "tiles without features have no bytes");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod clip;
mod cluster;
mod id;
mod kdtree;
mod parse;
mod simplify;
mod tiler;

use std::cell::RefCell;
use std::sync::Arc;

use level_mvt::{GeomType, LayerWriter, TileWriter, Value as MvtValue};
use level_style::{ClusterOp, Expression, GeoJsonSource};
use serde_json::Value;

use cluster::{AggregateValue, ChildRef, Clusters, Node, abbreviate, leaf_tree};
pub use id::{FeatureId, feature_key};
use kdtree::KdTree;
use parse::{Parsed, PointRec, Prop, Table};
use tiler::{TileGeometry, Tiler};

/// The extent of GeoJSON tiles, in tile units: the one tile builds use ([`crate::bucket::EXTENT`]).
pub const EXTENT: u32 = crate::bucket::EXTENT;
/// A tile's width in dp.
pub(crate) const TILE_DP: f64 = 512.0;
/// The deepest zoom a source can be tiled at.
pub const MAX_ZOOM: u8 = 24;
/// The largest buffer, in dp: a whole tile.
pub const MAX_BUFFER: f64 = 512.0;

/// Why GeoJSON data couldn't be indexed at all. (Bad features are skipped instead: see
/// [`GeoJsonIndex::skipped`].)
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GeoJsonError {
    /// The bytes aren't JSON.
    #[error("invalid JSON: {0}")]
    Json(String),
    /// The JSON isn't a GeoJSON object.
    #[error("not GeoJSON: {0}")]
    NotGeoJson(String),
}

/// An aggregated cluster property: `name` combines `value` over each cluster's points with `op`.
#[derive(Clone, Debug, PartialEq)]
pub struct ClusterAggregate {
    /// The property's name in cluster features.
    pub name: String,
    /// How values combine.
    pub op: ClusterOp,
    /// The value per point (a Number for `sum`, `min` and `max`, a Bool for `any` and `all`), evaluated with the
    /// point's properties. Points where it fails don't count.
    pub value: Expression,
}

/// How points are clustered.
#[derive(Clone, Debug, PartialEq)]
pub struct ClusterOptions {
    /// Points within this many dp of a cluster's first point join it.
    pub radius: f64,
    /// The highest zoom that clusters; deeper tiles show every point.
    pub max_zoom: u8,
    /// Aggregated properties.
    pub aggregates: Vec<ClusterAggregate>,
}

/// How a GeoJSON source is tiled. The defaults are `docs/STYLE.md` §3.2's.
#[derive(Clone, Debug, PartialEq)]
pub struct GeoJsonOptions {
    /// The deepest zoom tiled, up to [`MAX_ZOOM`]; deeper views over-zoom its tiles.
    pub max_zoom: u8,
    /// The simplification tolerance, in dp at each zoom.
    pub tolerance: f64,
    /// The tile buffer, in dp (up to [`MAX_BUFFER`]).
    pub buffer: f64,
    /// A property to take feature ids from, in place of the GeoJSON `id`.
    pub promote_id: Option<String>,
    /// Clustering of points, if on.
    pub cluster: Option<ClusterOptions>,
}

impl Default for GeoJsonOptions {
    fn default() -> Self {
        Self { max_zoom: 18, tolerance: 0.375, buffer: 128.0, promote_id: None, cluster: None }
    }
}

impl GeoJsonOptions {
    /// The options a style's GeoJSON source sets.
    pub fn from_source(source: &GeoJsonSource) -> Self {
        let cluster = source.cluster.then(|| ClusterOptions {
            radius: source.cluster_radius,
            max_zoom: source.cluster_max_zoom,
            aggregates: source
                .cluster_properties
                .iter()
                .map(|(name, p)| ClusterAggregate { name: name.clone(), op: p.op, value: p.value.clone() })
                .collect(),
        });
        Self {
            max_zoom: source.max_zoom,
            tolerance: source.tolerance,
            buffer: f64::from(source.buffer),
            promote_id: source.promote_id.clone(),
            cluster,
        }
    }

    /// The options with every number in range: zooms up to [`MAX_ZOOM`], a buffer of 0 to [`MAX_BUFFER`] dp, and a
    /// tolerance and radius that are finite and not negative (0 otherwise).
    fn sanitized(&self) -> Self {
        let finite = |v: f64| if v.is_finite() { v.max(0.0) } else { 0.0 };
        let mut options = self.clone();
        options.max_zoom = options.max_zoom.min(MAX_ZOOM);
        options.tolerance = finite(options.tolerance);
        options.buffer = finite(options.buffer).min(MAX_BUFFER);
        if let Some(cluster) = &mut options.cluster {
            cluster.max_zoom = cluster.max_zoom.min(MAX_ZOOM);
            cluster.radius = finite(cluster.radius);
        }
        options
    }
}

/// Maps projected coordinates to one tile's units. Positions are rounded on the whole world's grid first and then
/// moved to the tile, so a point on a tile border gets exactly the same position in the tiles on both sides.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TileTransform {
    /// The world's width in tile units at this zoom.
    world: f64,
    origin: [i64; 2],
}

impl TileTransform {
    pub fn new(z: u8, x: u32, y: u32) -> Self {
        let extent = i64::from(EXTENT);
        Self { world: f64::from(z).exp2() * f64::from(EXTENT), origin: [i64::from(x) * extent, i64::from(y) * extent] }
    }

    /// `[x, y]` in the tile's units.
    #[inline]
    pub fn apply(&self, x: f64, y: f64) -> [i32; 2] {
        // What a tile shows is within its buffer, so these fit easily; saturating keeps absurd input harmless.
        let to = |v: f64, origin: i64| {
            ((v * self.world).round() as i64).saturating_sub(origin).clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                as i32
        };
        [to(x, self.origin[0]), to(y, self.origin[1])]
    }
}

/// A point or a cluster, as the cluster queries return them.
#[derive(Clone, Debug, PartialEq)]
pub struct PointFeature {
    /// The feature's id; `None` for clusters (their id is the `cluster_id` property) and points without one.
    pub id: Option<FeatureId>,
    /// `[longitude, latitude]`: a point's as the data gave it, a cluster's weighted centre.
    pub position: [f64; 2],
    /// A point's properties, or a cluster's (`cluster`, `cluster_id`, `point_count`, `point_count_abbreviated` and
    /// the aggregates).
    pub properties: serde_json::Map<String, Value>,
}

impl PointFeature {
    /// Whether this is a cluster.
    pub fn is_cluster(&self) -> bool {
        self.properties.get("cluster") == Some(&Value::Bool(true))
    }

    /// The cluster's id, for a cluster.
    pub fn cluster_id(&self) -> Option<u64> {
        if self.is_cluster() { self.properties.get("cluster_id").and_then(Value::as_u64) } else { None }
    }

    /// The feature as a GeoJSON `Feature`.
    pub fn to_geojson(&self) -> Value {
        let mut feature = serde_json::Map::new();
        feature.insert("type".into(), "Feature".into());
        if let Some(id) = &self.id {
            feature.insert("id".into(), id.to_json());
        }
        feature.insert(
            "geometry".into(),
            serde_json::json!({ "type": "Point", "coordinates": [self.position[0], self.position[1]] }),
        );
        feature.insert("properties".into(), Value::Object(self.properties.clone()));
        Value::Object(feature)
    }
}

/// GeoJSON data, indexed for tiling (see the module docs). Cheap to share across threads in an `Arc`.
#[derive(Debug)]
pub struct GeoJsonIndex {
    options: GeoJsonOptions,
    table: Table,
    points: Vec<PointRec>,
    /// The points' level, when they aren't clustered.
    leaves: Option<Arc<KdTree<Node>>>,
    clusters: Option<Clusters>,
    tiler: Tiler,
    skipped: usize,
    problem: Option<String>,
}

thread_local! {
    /// Each thread's reusable tile layer.
    static LAYER: RefCell<LayerWriter> = RefCell::new(LayerWriter::new(""));
}

/// What goes into a tile, in the order it goes: `(feature order, kind, tie-break, what)`.
type Item = (u32, u8, u32, TileItem);

#[derive(Clone, Copy, Debug)]
enum TileItem {
    /// The shape with this index in the tile's geometry.
    Shape(usize),
    /// Points of one feature, from this range of the tile's point list.
    Points(u32, u32),
    /// A cluster, by number, at `[x, y]` in tile units.
    Cluster(usize, [i32; 2]),
}

impl GeoJsonIndex {
    /// Indexes GeoJSON data: a `FeatureCollection`, a `Feature` or a geometry. Features that can't be read are
    /// skipped (see [`skipped`](Self::skipped)).
    ///
    /// # Errors
    /// When the data isn't a GeoJSON object at all.
    pub fn new(data: &Value, options: &GeoJsonOptions) -> Result<Self, GeoJsonError> {
        let options = options.sanitized();
        let Parsed { table, shapes, points, skipped, problem } = parse::parse(data, &options)?;
        let (leaves, clusters) = match &options.cluster {
            Some(cluster) if !points.is_empty() => {
                (None, Some(Clusters::new(&points, &table, cluster.radius, cluster.max_zoom, &cluster.aggregates)))
            }
            _ => (Some(leaf_tree(&points)), None),
        };
        let tiler = Tiler::new(&shapes, options.max_zoom, options.tolerance, options.buffer);
        Ok(Self { options, table, points, leaves, clusters, tiler, skipped, problem })
    }

    /// Indexes GeoJSON text (UTF-8, with or without a byte order mark). See [`new`](Self::new).
    ///
    /// # Errors
    /// When the bytes aren't JSON, or the JSON isn't a GeoJSON object.
    pub fn from_slice(bytes: &[u8], options: &GeoJsonOptions) -> Result<Self, GeoJsonError> {
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let data: Value = serde_json::from_slice(bytes).map_err(|e| GeoJsonError::Json(e.to_string()))?;
        Self::new(&data, options)
    }

    /// The options, as used (numbers brought into range).
    pub fn options(&self) -> &GeoJsonOptions {
        &self.options
    }

    /// The deepest zoom with tiles; deeper views over-zoom them.
    pub fn max_zoom(&self) -> u8 {
        self.options.max_zoom
    }

    /// The number of features indexed.
    pub fn feature_count(&self) -> usize {
        self.table.len()
    }

    /// The number of features (and members of geometry collections) that were skipped because they couldn't be read.
    pub fn skipped(&self) -> usize {
        self.skipped
    }

    /// What was wrong with the first feature skipped.
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// The id behind a key that this source's tiles carry (see [`feature_key`]): the data's id, for a hashed key; the
    /// key itself, as [`FeatureId::Unsigned`], otherwise.
    pub fn feature_id(&self, key: u64) -> FeatureId {
        self.table.feature_id(key)
    }

    /// The zoom from which the cluster `cluster_id` shows as its children: where tapping a cluster should zoom to.
    /// `None` if there is no such cluster.
    pub fn expansion_zoom(&self, cluster_id: u64) -> Option<u8> {
        self.clusters.as_ref()?.expansion_zoom(cluster_id)
    }

    /// The points and clusters the cluster `cluster_id` splits into at its [expansion zoom](Self::expansion_zoom).
    /// `None` if there is no such cluster.
    pub fn children(&self, cluster_id: u64) -> Option<Vec<PointFeature>> {
        let clusters = self.clusters.as_ref()?;
        Some(clusters.children(cluster_id)?.map(|child| self.point_feature(clusters, child)).collect())
    }

    /// The points of the cluster `cluster_id`, at most `limit` of them after skipping `offset` (for paging). `None` if
    /// there is no such cluster.
    pub fn leaves(&self, cluster_id: u64, limit: usize, offset: usize) -> Option<Vec<PointFeature>> {
        let clusters = self.clusters.as_ref()?;
        let leaves = clusters.leaves(cluster_id, limit, offset)?;
        Some(leaves.into_iter().map(|point| self.point_feature(clusters, ChildRef::Point(point))).collect())
    }

    fn point_feature(&self, clusters: &Clusters, child: ChildRef) -> PointFeature {
        match child {
            ChildRef::Point(point) => {
                let point = &self.points[point];
                PointFeature {
                    id: self.table.id(point.feature).map(|key| self.table.feature_id(key)),
                    position: point.lng_lat,
                    properties: self.table.properties_json(point.feature),
                }
            }
            ChildRef::Cluster(number) => {
                let (x, y, points, _) = clusters.record(number);
                let position = level_geo::MercatorPoint::new(x, y).to_lng_lat();
                let mut properties = serde_json::Map::new();
                properties.insert("cluster".into(), true.into());
                properties.insert("cluster_id".into(), (number as u64).into());
                properties.insert("point_count".into(), points.into());
                properties.insert("point_count_abbreviated".into(), abbreviate(u64::from(points)).into());
                for (name, value) in clusters.aggregates(number) {
                    let value = match value {
                        AggregateValue::Number(n) => Value::from(n),
                        AggregateValue::Bool(b) => Value::from(b),
                    };
                    properties.insert(name.to_owned(), value);
                }
                PointFeature { id: None, position: [position.lng, position.lat], properties }
            }
        }
    }

    /// Tile `z/x/y` as MVT bytes (one layer named `""`, extent [`EXTENT`]), or `None` when no feature reaches it. Zooms
    /// beyond [`max_zoom`](Self::max_zoom) have no tiles: over-zoom the tile at `max_zoom` instead.
    pub fn tile(&self, z: u8, x: u32, y: u32) -> Option<Vec<u8>> {
        if z > self.options.max_zoom || x >> z != 0 || y >> z != 0 {
            return None;
        }
        let geometry = self.tiler.tile(z, x, y);
        let transform = TileTransform::new(z, x, y);
        let mut items: Vec<Item> = Vec::new();
        if let Some(geometry) = &geometry {
            items.extend(geometry.shapes.iter().enumerate().map(|(i, s)| (s.feature, 0, i as u32, TileItem::Shape(i))));
        }
        // Points and clusters in the tile and its buffer, in any world copy.
        let mut points: Vec<(u32, [i32; 2])> = Vec::new();
        let level = match (&self.clusters, &self.leaves) {
            (Some(clusters), _) => Some(clusters.level_at(z)),
            (None, Some(leaves)) => Some(&**leaves),
            (None, None) => None,
        };
        if let Some(level) = level.filter(|level| !level.is_empty()) {
            let size = 1.0 / f64::from(z).exp2();
            let k = self.options.buffer / TILE_DP * size;
            let (x0, y0) = (f64::from(x) * size, f64::from(y) * size);
            let (min, max) = ([x0 - k, y0 - k], [x0 + size + k, y0 + size + k]);
            for shift in [-1.0, 0.0, 1.0] {
                // Points are in 0 ≤ x < 1: `shift` moves them to the world copy west (-1) or east (+1).
                if max[0] - shift < 0.0 || min[0] - shift >= 1.0 {
                    continue;
                }
                level.range([min[0] - shift, min[1]], [max[0] - shift, max[1]], |i| {
                    let node = &level.items()[i];
                    let position = transform.apply(node.x + shift, node.y);
                    match node.item() {
                        ChildRef::Point(point) => points.push((point as u32, position)),
                        ChildRef::Cluster(number) => {
                            let clusters = self.clusters.as_ref().expect("clusters come from the cluster levels");
                            let (_, _, _, first) = clusters.record(number);
                            let feature = self.points[first as usize].feature;
                            items.push((feature, 1, first, TileItem::Cluster(number, position)));
                        }
                    }
                });
            }
        }
        // A MultiPoint's points in the tile make one feature.
        points.sort_unstable_by_key(|&(point, [x, _])| (point, x));
        let mut start = 0;
        while start < points.len() {
            let feature = self.points[points[start].0 as usize].feature;
            let end =
                start + points[start..].iter().take_while(|p| self.points[p.0 as usize].feature == feature).count();
            items.push((feature, 1, points[start].0, TileItem::Points(start as u32, end as u32)));
            start = end;
        }
        if items.is_empty() {
            return None;
        }
        items.sort_unstable_by_key(|&(feature, kind, tie, _)| (feature, kind, tie));
        let bytes = LAYER.with(|layer| {
            let mut layer = layer.borrow_mut();
            layer.clear("");
            self.write_items(&mut layer, &items, geometry.as_deref(), &points);
            let mut tile = TileWriter::new();
            tile.push_layer(&layer);
            tile.finish()
        });
        Some(bytes)
    }

    /// Writes a tile's features into `layer`.
    fn write_items(
        &self,
        layer: &mut LayerWriter,
        items: &[Item],
        geometry: Option<&TileGeometry>,
        points: &[(u32, [i32; 2])],
    ) {
        let mut buffer: Vec<[i32; 2]> = Vec::new();
        for &(feature, _, _, item) in items {
            match item {
                TileItem::Shape(i) => {
                    let Some(geometry) = geometry else { continue };
                    let polygon = geometry.shapes[i].polygon;
                    let mut writer = layer.feature(if polygon { GeomType::Polygon } else { GeomType::LineString });
                    for (points, exterior) in geometry.parts(i) {
                        if polygon {
                            writer.ring(points, exterior);
                        } else {
                            writer.line(points);
                        }
                    }
                    if writer.has_geometry() {
                        self.feature_data(&mut writer, feature);
                        writer.finish();
                    }
                }
                TileItem::Points(start, end) => {
                    buffer.clear();
                    buffer.extend(points[start as usize..end as usize].iter().map(|&(_, p)| p));
                    let mut writer = layer.feature(GeomType::Point);
                    writer.points(&buffer);
                    self.feature_data(&mut writer, feature);
                    writer.finish();
                }
                TileItem::Cluster(number, position) => {
                    let Some(clusters) = &self.clusters else { continue };
                    let (_, _, count, _) = clusters.record(number);
                    let mut writer = layer.feature(GeomType::Point);
                    writer.points(&[position]);
                    writer.property("cluster", MvtValue::Bool(true));
                    writer.property("cluster_id", MvtValue::UInt(number as u64));
                    writer.property("point_count", MvtValue::UInt(u64::from(count)));
                    writer.property("point_count_abbreviated", MvtValue::String(&abbreviate(u64::from(count))));
                    for (name, value) in clusters.aggregates(number) {
                        let value = match value {
                            AggregateValue::Number(n) => MvtValue::Double(n),
                            AggregateValue::Bool(b) => MvtValue::Bool(b),
                        };
                        writer.property(name, value);
                    }
                    writer.finish();
                }
            }
        }
    }

    /// Writes a feature's id and properties.
    fn feature_data(&self, writer: &mut level_mvt::FeatureWriter<'_>, feature: u32) {
        if let Some(id) = self.table.id(feature) {
            writer.set_id(id);
        }
        for &[k, v] in self.table.tags(feature) {
            let value = match self.table.value(v) {
                Prop::String(s) => MvtValue::String(s),
                Prop::UInt(n) => MvtValue::UInt(*n),
                Prop::SInt(n) => MvtValue::SInt(*n),
                Prop::Double(n) => MvtValue::Double(*n),
                Prop::Bool(b) => MvtValue::Bool(*b),
            };
            writer.property(self.table.key(k), value);
        }
    }
}

#[cfg(test)]
mod tests;
