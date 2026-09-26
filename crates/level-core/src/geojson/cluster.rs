//! Point clustering: a hierarchy of clusters, one level per zoom, built once when the data is indexed.
//!
//! The deepest level holds the points themselves (the level shown beyond the clustering's maximum zoom). Each level
//! above is made from the one below it, greedily: in a fixed order, every item not yet taken becomes a cluster with
//! the untaken items within the cluster radius of it, if there are any; otherwise it moves up unchanged. The radius is
//! in dp, so it covers a quarter of the area at each level down. A cluster sits at the weighted centre of what it
//! took, counts their points and combines their aggregated properties, and remembers its children and the zoom it
//! formed at, so it can be taken apart again: its children show from the next zoom level ([`Clusters::expansion_zoom`]).
//!
//! The levels are k-d trees, so forming a level takes one radius query per item, and cutting a tile out of a level one
//! range query. A level where nothing clustered is shared with the level below.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use level_style::{ClusterOp, EvalContext, FeatureAccess, GeometryType, Value};

use super::kdtree::{KdTree, Positioned};
use super::parse::{PointRec, Prop, Table};
use super::{ClusterAggregate, FeatureId, TILE_DP};

/// Marks a [`Node::id`] as a cluster's number rather than a point's.
const CLUSTER: u32 = 1 << 31;

/// An item of a level: a point or a cluster.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Node {
    pub x: f64,
    pub y: f64,
    /// The number of points it stands for.
    pub points: u32,
    /// A point's number (in the source's points), or [`CLUSTER`] and a cluster's number.
    pub id: u32,
}

impl Node {
    /// What the node is: a point or a cluster.
    pub fn item(&self) -> ChildRef {
        ChildRef::from_id(self.id)
    }
}

impl Positioned for Node {
    fn position(&self) -> [f64; 2] {
        [self.x, self.y]
    }
}

/// A cluster.
#[derive(Clone, Debug, PartialEq)]
struct Record {
    x: f64,
    y: f64,
    points: u32,
    /// The lowest number of its points: tiles show it where that point would be in data order.
    first: u32,
    /// The zoom level it formed at: its children show from the next one.
    zoom: u8,
    /// Its children, as [`Node::id`]s in `Clusters::children`.
    children: Range<u32>,
}

/// The cluster hierarchy of a source's points.
#[derive(Debug)]
pub(crate) struct Clusters {
    /// Level `z` for every zoom from 0 to the highest that clusters, then the points' level.
    levels: Vec<Arc<KdTree<Node>>>,
    clusters: Vec<Record>,
    children: Vec<u32>,
    /// The aggregated properties' names and how they combine.
    aggregates: Vec<(String, ClusterOp)>,
    /// Each point's values of the aggregated properties, `aggregates.len()` per point; NaN where the value failed.
    point_values: Vec<f64>,
    /// Each cluster's combined values, likewise.
    cluster_values: Vec<f64>,
}

/// A point's properties, as cluster property expressions read them.
struct PointAccess<'t> {
    table: &'t Table,
    feature: u32,
}

impl FeatureAccess for PointAccess<'_> {
    fn property(&self, key: &str) -> Option<Value<'_>> {
        self.table.property(self.feature, key).map(|prop| match prop {
            Prop::String(s) => Value::String(Cow::Borrowed(s)),
            Prop::UInt(n) => Value::Number(*n as f64),
            Prop::SInt(n) => Value::Number(*n as f64),
            Prop::Double(n) => Value::Number(*n),
            Prop::Bool(b) => Value::Bool(*b),
        })
    }

    fn id(&self) -> Option<Value<'_>> {
        let id = self.table.feature_id(self.table.id(self.feature)?);
        Some(match id {
            FeatureId::Unsigned(n) => Value::Number(n as f64),
            FeatureId::Number(n) => Value::Number(n),
            FeatureId::String(s) => Value::String(Cow::Owned(s)),
        })
    }

    fn geometry_type(&self) -> GeometryType {
        GeometryType::Point
    }
}

/// Combines two values of an aggregated property. NaN (no value) gives way to the other.
fn combine(op: ClusterOp, a: f64, b: f64) -> f64 {
    if a.is_nan() {
        return b;
    }
    if b.is_nan() {
        return a;
    }
    match op {
        ClusterOp::Sum => a + b,
        ClusterOp::Min => a.min(b),
        ClusterOp::Max => a.max(b),
        ClusterOp::Any => f64::from(u8::from(a != 0.0 || b != 0.0)),
        ClusterOp::All => f64::from(u8::from(a != 0.0 && b != 0.0)),
    }
}

impl Clusters {
    /// Clusters `points` at every zoom up to `max_zoom`, `radius` dp apart, aggregating `aggregates`.
    pub fn new(points: &[PointRec], table: &Table, radius: f64, max_zoom: u8, aggregates: &[ClusterAggregate]) -> Self {
        let n = aggregates.len();
        let mut point_values = vec![f64::NAN; points.len() * n];
        if n > 0 {
            let cx = EvalContext::default();
            for (values, point) in point_values.chunks_exact_mut(n).zip(points) {
                let access = PointAccess { table, feature: point.feature };
                let cx = cx.with_feature(&access);
                for (value, aggregate) in values.iter_mut().zip(aggregates) {
                    let v = if aggregate.op.is_boolean() {
                        aggregate.value.eval_bool(&cx).map(|b| f64::from(u8::from(b)))
                    } else {
                        aggregate.value.eval_number(&cx)
                    };
                    *value = v.unwrap_or(f64::NAN);
                }
            }
        }
        let mut clusters = Clusters {
            levels: Vec::new(),
            clusters: Vec::new(),
            children: Vec::new(),
            aggregates: aggregates.iter().map(|a| (a.name.clone(), a.op)).collect(),
            point_values,
            cluster_values: Vec::new(),
        };
        let mut levels = vec![leaf_tree(points)];
        for zoom in (0..=max_zoom).rev() {
            let below = levels.last().expect("the points' level").clone();
            levels.push(clusters.level(&below, zoom, radius));
        }
        levels.reverse();
        clusters.levels = levels;
        clusters
    }

    /// Forms level `zoom` from the level below it.
    fn level(&mut self, below: &Arc<KdTree<Node>>, zoom: u8, radius_dp: f64) -> Arc<KdTree<Node>> {
        let r = radius_dp / (TILE_DP * f64::from(zoom).exp2());
        let items = below.items();
        let n = self.aggregates.len();
        let mut taken = vec![false; items.len()];
        let mut next = Vec::with_capacity(items.len());
        let mut neighbours = Vec::new();
        let mut values = vec![0.0; n];
        let mut formed = false;
        for (i, &node) in items.iter().enumerate() {
            if taken[i] {
                continue;
            }
            taken[i] = true;
            neighbours.clear();
            below.within([node.x, node.y], r, |j| {
                if !taken[j] {
                    neighbours.push(j);
                }
            });
            if neighbours.is_empty() {
                next.push(node);
                continue;
            }
            formed = true;
            let start = self.children.len() as u32;
            values.copy_from_slice(self.values(node.id));
            let weight = f64::from(node.points);
            let (mut points, mut wx, mut wy) = (u64::from(node.points), node.x * weight, node.y * weight);
            let mut first = self.first(node.id);
            self.children.push(node.id);
            // In a fixed order, so the cluster is the same however the tree's query visits them.
            neighbours.sort_unstable();
            for &j in &neighbours {
                taken[j] = true;
                let other = items[j];
                let weight = f64::from(other.points);
                points += u64::from(other.points);
                wx += other.x * weight;
                wy += other.y * weight;
                first = first.min(self.first(other.id));
                self.children.push(other.id);
                for (k, v) in values.iter_mut().enumerate() {
                    *v = combine(self.aggregates[k].1, *v, self.values(other.id)[k]);
                }
            }
            let points = u32::try_from(points).unwrap_or(u32::MAX);
            let (x, y) = (wx / f64::from(points), wy / f64::from(points));
            let number = self.clusters.len() as u32;
            self.clusters.push(Record { x, y, points, first, zoom, children: start..self.children.len() as u32 });
            self.cluster_values.extend_from_slice(&values);
            next.push(Node { x, y, points, id: CLUSTER | number });
        }
        if formed { Arc::new(KdTree::new(next)) } else { below.clone() }
    }

    /// The lowest point number in a point or cluster.
    fn first(&self, id: u32) -> u32 {
        match ChildRef::from_id(id) {
            ChildRef::Point(point) => point as u32,
            ChildRef::Cluster(number) => self.clusters[number].first,
        }
    }

    /// The aggregated values of a point or cluster.
    fn values(&self, id: u32) -> &[f64] {
        let n = self.aggregates.len();
        let (values, i) = if id & CLUSTER != 0 {
            (&self.cluster_values, (id & !CLUSTER) as usize)
        } else {
            (&self.point_values, id as usize)
        };
        values.get(i * n..(i + 1) * n).unwrap_or_default()
    }

    /// The level shown at `zoom`.
    pub fn level_at(&self, zoom: u8) -> &KdTree<Node> {
        let last = self.levels.len() - 1;
        &self.levels[usize::from(zoom).min(last)]
    }

    /// The number of the cluster with id `cluster_id`: clusters are numbered from 0 as they form, the deepest level
    /// first, and a cluster's id is its number.
    fn number(&self, cluster_id: u64) -> Option<usize> {
        usize::try_from(cluster_id).ok().filter(|&number| number < self.clusters.len())
    }

    /// Where cluster `number` is, how many points it has, and its lowest point number.
    pub fn record(&self, number: usize) -> (f64, f64, u32, u32) {
        let record = &self.clusters[number];
        (record.x, record.y, record.points, record.first)
    }

    /// The properties cluster `number` shows in tiles, beyond the reserved ones: each aggregate that has a value, as a
    /// number (`sum`, `min`, `max`) or a bool (`any`, `all`).
    pub fn aggregates(&self, number: usize) -> impl Iterator<Item = (&str, AggregateValue)> + '_ {
        self.aggregates.iter().zip(self.values(CLUSTER | number as u32)).filter(|(_, v)| !v.is_nan()).map(
            |((name, op), &v)| {
                let value = if op.is_boolean() { AggregateValue::Bool(v != 0.0) } else { AggregateValue::Number(v) };
                (name.as_str(), value)
            },
        )
    }

    /// The zoom from which cluster `cluster_id` shows as its children: the level after the one it formed at (every
    /// cluster has at least two children, so they are never just the cluster again).
    pub fn expansion_zoom(&self, cluster_id: u64) -> Option<u8> {
        Some(self.clusters[self.number(cluster_id)?].zoom + 1)
    }

    /// The children of cluster `cluster_id`, as [`Node::id`]s: points and clusters.
    pub fn children(&self, cluster_id: u64) -> Option<impl Iterator<Item = ChildRef> + '_> {
        let record = &self.clusters[self.number(cluster_id)?];
        let children = &self.children[record.children.start as usize..record.children.end as usize];
        Some(children.iter().map(|&id| ChildRef::from_id(id)))
    }

    /// The numbers of the points in cluster `cluster_id`, in child order, skipping `offset` and taking at most
    /// `limit`.
    pub fn leaves(&self, cluster_id: u64, limit: usize, offset: usize) -> Option<Vec<usize>> {
        let number = self.number(cluster_id)?;
        let mut out = Vec::new();
        let mut skip = offset;
        let mut stack = vec![CLUSTER | number as u32];
        while let Some(id) = stack.pop() {
            if out.len() >= limit {
                break;
            }
            match ChildRef::from_id(id) {
                ChildRef::Point(_) if skip > 0 => skip -= 1,
                ChildRef::Point(point) => out.push(point),
                ChildRef::Cluster(c) => {
                    let record = &self.clusters[c];
                    // A whole cluster inside the offset is skipped without walking it.
                    if skip >= record.points as usize {
                        skip -= record.points as usize;
                        continue;
                    }
                    let children = &self.children[record.children.start as usize..record.children.end as usize];
                    stack.extend(children.iter().rev());
                }
            }
        }
        Some(out)
    }
}

/// The level of the points themselves: every point as a node.
pub(crate) fn leaf_tree(points: &[PointRec]) -> Arc<KdTree<Node>> {
    let nodes = points.iter().enumerate().map(|(i, p)| Node { x: p.x, y: p.y, points: 1, id: i as u32 }).collect();
    Arc::new(KdTree::new(nodes))
}

/// A value of an aggregated cluster property.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AggregateValue {
    Number(f64),
    Bool(bool),
}

/// A child of a cluster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChildRef {
    /// A point's number.
    Point(usize),
    /// A cluster's number.
    Cluster(usize),
}

impl ChildRef {
    fn from_id(id: u32) -> Self {
        if id & CLUSTER != 0 { ChildRef::Cluster((id & !CLUSTER) as usize) } else { ChildRef::Point(id as usize) }
    }
}

/// `point_count_abbreviated`: counts below 1000 as they are, then in thousands (`k`), millions (`M`) and so on, with
/// one decimal below 10 of a unit (`1.2k`, `12k`, `999k`, `1M`), rounded half up.
pub(crate) fn abbreviate(count: u64) -> String {
    if count < 1000 {
        return count.to_string();
    }
    let count = u128::from(count);
    let mut unit = 1000u128;
    for suffix in ["k", "M", "G", "T", "P", "E"] {
        let tenths = (count * 10 + unit / 2) / unit;
        if tenths < 100 {
            return match tenths % 10 {
                0 => format!("{}{suffix}", tenths / 10),
                decimal => format!("{}.{decimal}{suffix}", tenths / 10),
            };
        }
        let whole = (count + unit / 2) / unit;
        if whole < 1000 || suffix == "E" {
            return format!("{whole}{suffix}");
        }
        unit *= 1000;
    }
    unreachable!("the last unit returns")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abbreviations() {
        let cases = [
            (0, "0"),
            (999, "999"),
            (1000, "1k"),
            (1049, "1k"),
            (1050, "1.1k"),
            (1234, "1.2k"),
            (9949, "9.9k"),
            (9950, "10k"),
            (12_345, "12k"),
            (999_499, "999k"),
            (999_500, "1M"),
            (1_250_000, "1.3M"),
            (12_345_678, "12M"),
            (u64::MAX, "18E"),
        ];
        for (count, text) in cases {
            assert_eq!(abbreviate(count), text, "{count}");
        }
    }

    #[test]
    fn combining_values() {
        let nan = f64::NAN;
        assert_eq!(combine(ClusterOp::Sum, 2.0, 3.0), 5.0);
        assert_eq!(combine(ClusterOp::Sum, nan, 3.0), 3.0);
        assert_eq!(combine(ClusterOp::Min, 2.0, nan), 2.0);
        assert!(combine(ClusterOp::Max, nan, nan).is_nan());
        assert_eq!(combine(ClusterOp::Max, -2.0, -3.0), -2.0);
        assert_eq!(combine(ClusterOp::Any, 0.0, 1.0), 1.0);
        assert_eq!(combine(ClusterOp::All, 0.0, 1.0), 0.0);
        assert_eq!(combine(ClusterOp::All, 1.0, 1.0), 1.0);
    }
}
