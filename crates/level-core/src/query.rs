//! Rendered-feature queries: which of a tile's features a layer draws at a point or in an area (`docs/PLAN.md` §4.8
//! "Queries and events").
//!
//! A tile keeps the MVT bytes it was built from. A query decodes the features of the layers it asks about again,
//! keeps those each layer draws (the right geometry type, and its filter at the zoom the tile was built for), and
//! tests their geometry in tile units: a fill must contain or touch the area, a line pass within half its width (and
//! its offset) of it, a circle within its radius and stroke. Symbols aren't tested here: the runtime tests them where
//! they're placed on screen.

use level_mvt::{Feature, GeomType, Geometry, Tile};
use level_style::{EvalContext, Expression, GeometryType, Layer, LayerKind, Palette, Property};

use crate::bucket::{BuildError, EXTENT, MvtFeature};

/// A style layer to test.
#[derive(Clone, Copy, Debug)]
pub struct QueryLayer<'a> {
    /// The style layer's index.
    pub layer: u32,
    /// The MVT layer it reads.
    pub source_layer: &'a str,
    /// Which features it draws; `None` draws them all.
    pub filter: Option<&'a Expression>,
    /// How it draws them.
    pub shape: QueryShape<'a>,
}

impl<'a> QueryLayer<'a> {
    /// What a query of style layer `layer` (at `index` in its style) tests. `None` for layers this doesn't test:
    /// backgrounds, and symbols (tested where they're placed).
    pub fn from_style_layer(index: u32, layer: &'a Layer) -> Option<Self> {
        let shape = match &layer.kind {
            LayerKind::Fill(_) => QueryShape::Fill,
            LayerKind::Line(line) => QueryShape::Line { width: &line.paint.width, offset: &line.paint.offset },
            LayerKind::Circle(circle) => {
                QueryShape::Circle { radius: &circle.paint.radius, stroke_width: &circle.paint.stroke_width }
            }
            LayerKind::Background(_) | LayerKind::Symbol(_) => return None,
        };
        // A GeoJSON source's tiles have one layer, with no name.
        let source_layer = layer.source_layer.as_deref().unwrap_or_default();
        Some(Self { layer: index, source_layer, filter: layer.filter.as_ref(), shape })
    }
}

/// How a layer draws its features, as far as hitting them goes. Widths and radii are in logical px.
#[derive(Clone, Copy, Debug)]
pub enum QueryShape<'a> {
    /// Filled polygons.
    Fill,
    /// Lines (and polygon outlines), `width` wide, moved sideways by `offset`.
    Line {
        /// `width`.
        width: &'a Property<f64>,
        /// `offset`.
        offset: &'a Property<f64>,
    },
    /// Circles at points.
    Circle {
        /// `radius`.
        radius: &'a Property<f64>,
        /// `stroke_width`, outside the radius.
        stroke_width: &'a Property<f64>,
    },
}

/// Where a query looks, in tile units ([`EXTENT`] across the tile).
#[derive(Clone, Debug, PartialEq)]
pub enum QueryArea {
    /// Within `radius` of `center` (a tap, with a finger's slop).
    Point {
        /// The point.
        center: [f64; 2],
        /// How far from it counts, in tile units.
        radius: f64,
    },
    /// Inside a convex polygon: a box on screen, brought onto the tile. Its corners in order, either way round.
    Polygon(Vec<[f64; 2]>),
}

/// A feature a query found.
#[derive(Clone, Debug, PartialEq)]
pub struct QueryHit {
    /// The style layer that draws it.
    pub layer: u32,
    /// Its position in its tile layer.
    pub feature: u32,
    /// Its id in the tile, if it has one.
    pub id: Option<u64>,
    /// Its geometry's type.
    pub geometry: GeometryType,
    /// Its properties, as in the tile (numbers keep whether they're whole).
    pub properties: serde_json::Map<String, serde_json::Value>,
    /// What it covers on the tile, in tile units: `[min_x, min_y, max_x, max_y]` of its geometry, grown by how far
    /// the layer draws past it (half a line's width and its offset, a circle's radius and stroke).
    pub bounds: [f64; 4],
}

/// What a query needs besides the tile and the area.
#[derive(Clone, Copy, Debug)]
pub struct QueryContext<'a> {
    /// The zoom the tile was built for: filters are evaluated there, as when it was built.
    pub filter_zoom: f64,
    /// The zoom the map shows: paint (widths, radii) is evaluated there, as it's drawn.
    pub zoom: f64,
    /// Tile units per logical px where the query is.
    pub units_per_px: f64,
    /// The palette paint is evaluated with.
    pub palette: &'a Palette,
}

/// Tests the features of `layers` in the tile `bytes` (inflated MVT) against `area`, and pushes the ones hit to `out`:
/// each layer's in feature order, layers in the order given.
///
/// # Errors
/// Only when the tile as a whole can't be read. Features that can't be decoded are skipped.
pub fn query_tile(
    bytes: &[u8],
    layers: &[QueryLayer<'_>],
    area: &QueryArea,
    cx: &QueryContext<'_>,
    out: &mut Vec<QueryHit>,
) -> Result<(), BuildError> {
    let tile = Tile::parse(bytes)?;
    let mut geometry = Geometry::default();
    let mut points: Vec<[f64; 2]> = Vec::new();
    for layer in layers {
        let Ok(Some(mvt)) = tile.layer(layer.source_layer) else { continue };
        let scale = f64::from(EXTENT) / f64::from(mvt.extent());
        for (index, feature) in (0u32..).zip(mvt.features()) {
            let Ok(feature) = feature else { continue };
            let geom_type = feature.geom_type();
            let drawn = match layer.shape {
                QueryShape::Fill => geom_type == GeomType::Polygon,
                QueryShape::Line { .. } => matches!(geom_type, GeomType::LineString | GeomType::Polygon),
                QueryShape::Circle { .. } => geom_type == GeomType::Point,
            };
            if !drawn {
                continue;
            }
            let access = MvtFeature { feature: &feature, keys: &[] };
            if let Some(filter) = layer.filter {
                let eval = EvalContext::new(cx.palette).with_zoom(cx.filter_zoom).with_feature(&access);
                if filter.eval_bool(&eval) != Some(true) {
                    continue;
                }
            }
            if feature.geometry(&mut geometry).is_err() {
                continue;
            }
            points.clear();
            points.extend(geometry.points().iter().map(|&[x, y]| [f64::from(x) * scale, f64::from(y) * scale]));
            let paint = EvalContext::new(cx.palette).with_zoom(cx.zoom).with_feature(&access);
            // How far past its geometry the layer draws, in tile units.
            let reach = match layer.shape {
                QueryShape::Fill => 0.0,
                QueryShape::Line { width, offset } => width.eval(&paint) / 2.0 + offset.eval(&paint).abs(),
                QueryShape::Circle { radius, stroke_width } => radius.eval(&paint) + stroke_width.eval(&paint),
            } * cx.units_per_px;
            let hit = match layer.shape {
                QueryShape::Fill => fill_hit(&geometry, &points, area),
                QueryShape::Line { .. } => line_hit(&geometry, &points, geom_type == GeomType::Polygon, area, reach),
                QueryShape::Circle { .. } => points.iter().any(|&p| distance_to_area(p, area) <= reach),
            };
            if hit {
                let [min_x, min_y, max_x, max_y] = points.iter().fold(
                    [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
                    |[a, b, c, d], &[x, y]| [a.min(x), b.min(y), c.max(x), d.max(y)],
                );
                out.push(QueryHit {
                    layer: layer.layer,
                    feature: index,
                    id: feature.id(),
                    geometry: match geom_type {
                        GeomType::Point => GeometryType::Point,
                        GeomType::LineString => GeometryType::Line,
                        _ => GeometryType::Polygon,
                    },
                    properties: properties(&feature),
                    bounds: [min_x - reach, min_y - reach, max_x + reach, max_y + reach],
                });
            }
        }
    }
    Ok(())
}

/// The properties of feature `index` of the tile layer `source_layer`, and its id and geometry type, as a query
/// reports them: for symbols, which the runtime hits itself. `None` if the tile has no such feature.
pub fn tile_feature(
    bytes: &[u8],
    source_layer: &str,
    index: u32,
) -> Option<(Option<u64>, GeometryType, PropertiesMap)> {
    let tile = Tile::parse(bytes).ok()?;
    let mvt = tile.layer(source_layer).ok()??;
    let feature = mvt.features().nth(usize::try_from(index).ok()?)?.ok()?;
    let geometry = match feature.geom_type() {
        GeomType::Point => GeometryType::Point,
        GeomType::LineString => GeometryType::Line,
        _ => GeometryType::Polygon,
    };
    Some((feature.id(), geometry, properties(&feature)))
}

/// A feature's properties as JSON.
pub type PropertiesMap = serde_json::Map<String, serde_json::Value>;

fn properties(feature: &Feature<'_, '_>) -> PropertiesMap {
    feature
        .properties()
        .map(|(key, value)| {
            let value = match value {
                level_mvt::Value::String(s) => serde_json::Value::from(s),
                level_mvt::Value::Bool(b) => serde_json::Value::from(b),
                level_mvt::Value::Int(n) | level_mvt::Value::SInt(n) => serde_json::Value::from(n),
                level_mvt::Value::UInt(n) => serde_json::Value::from(n),
                level_mvt::Value::Float(n) => number(f64::from(n)),
                level_mvt::Value::Double(n) => number(n),
            };
            (key.to_owned(), value)
        })
        .collect()
}

/// A JSON number, or null for NaN and infinities (which JSON can't hold).
fn number(n: f64) -> serde_json::Value {
    serde_json::Number::from_f64(n).map_or(serde_json::Value::Null, serde_json::Value::Number)
}

/// Whether polygons (`points` are `geometry`'s, in tile units) contain or touch `area`.
fn fill_hit(geometry: &Geometry, points: &[[f64; 2]], area: &QueryArea) -> bool {
    let mut start = 0usize;
    let mut rings: Vec<&[[f64; 2]]> = Vec::new();
    for polygon in geometry.polygons() {
        rings.clear();
        for ring in polygon.rings() {
            rings.push(&points[start..start + ring.len()]);
            start += ring.len();
        }
        if polygon_hit(&rings, area) {
            return true;
        }
    }
    false
}

/// Whether a polygon (its exterior ring first, then its holes) contains or touches `area`.
fn polygon_hit(rings: &[&[[f64; 2]]], area: &QueryArea) -> bool {
    let inside = |p: [f64; 2]| {
        // Even-odd over every ring: inside the exterior and outside the holes.
        rings.iter().filter(|ring| ring_contains(ring, p)).count() % 2 == 1
    };
    match area {
        QueryArea::Point { center, radius } => {
            inside(*center) || rings.iter().any(|ring| distance_to_ring(*center, ring) <= *radius)
        }
        QueryArea::Polygon(corners) => {
            corners.iter().any(|&c| inside(c))
                || rings.iter().any(|ring| ring.iter().any(|&p| convex_contains(corners, p)))
                || rings.iter().any(|ring| rings_cross(ring, corners))
        }
    }
}

/// Whether lines (`points` are `geometry`'s, in tile units) pass within `reach` of `area`. `closed`: polygon rings,
/// drawn as closed lines.
fn line_hit(geometry: &Geometry, points: &[[f64; 2]], closed: bool, area: &QueryArea, reach: f64) -> bool {
    let mut start = 0usize;
    for part in geometry.lines() {
        let line = &points[start..start + part.len()];
        start += part.len();
        let segments = line.windows(2).map(|w| (w[0], w[1]));
        let closing = closed.then(|| line.last().copied().zip(line.first().copied())).flatten();
        let hit = segments.chain(closing).any(|(a, b)| match area {
            QueryArea::Point { center, radius } => segment_distance(*center, a, b) <= reach + radius,
            QueryArea::Polygon(corners) => {
                convex_contains(corners, a)
                    || convex_contains(corners, b)
                    || edges(corners).any(|(c, d)| segments_distance(a, b, c, d) <= reach)
            }
        });
        if hit {
            return true;
        }
    }
    false
}

/// How far `p` is from `area` (0 inside it).
fn distance_to_area(p: [f64; 2], area: &QueryArea) -> f64 {
    match area {
        QueryArea::Point { center, radius } => (distance(p, *center) - radius).max(0.0),
        QueryArea::Polygon(corners) => {
            if convex_contains(corners, p) {
                0.0
            } else {
                edges(corners).map(|(a, b)| segment_distance(p, a, b)).fold(f64::INFINITY, f64::min)
            }
        }
    }
}

/// A ring's edges, closing it.
fn edges(ring: &[[f64; 2]]) -> impl Iterator<Item = ([f64; 2], [f64; 2])> + '_ {
    ring.iter().copied().zip(ring.iter().copied().cycle().skip(1)).take(ring.len())
}

/// Whether `p` is inside `ring` (crossing number; a closing point equal to the first changes nothing).
fn ring_contains(ring: &[[f64; 2]], p: [f64; 2]) -> bool {
    let mut inside = false;
    for (a, b) in edges(ring) {
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]) {
            inside = !inside;
        }
    }
    inside
}

/// Whether `p` is inside (or on) a convex polygon, whichever way round its corners go.
fn convex_contains(corners: &[[f64; 2]], p: [f64; 2]) -> bool {
    if corners.len() < 3 {
        return false;
    }
    let (mut left, mut right) = (false, false);
    for (a, b) in edges(corners) {
        let side = cross(a, b, p);
        left |= side > 0.0;
        right |= side < 0.0;
    }
    !(left && right)
}

/// Whether any edge of `ring` crosses any edge of `corners`.
fn rings_cross(ring: &[[f64; 2]], corners: &[[f64; 2]]) -> bool {
    edges(ring).any(|(a, b)| edges(corners).any(|(c, d)| segments_cross(a, b, c, d)))
}

fn distance_to_ring(p: [f64; 2], ring: &[[f64; 2]]) -> f64 {
    edges(ring).map(|(a, b)| segment_distance(p, a, b)).fold(f64::INFINITY, f64::min)
}

fn distance(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// Which side of `a`→`b` `p` is on: positive to the left (y down: clockwise), 0 on the line.
fn cross(a: [f64; 2], b: [f64; 2], p: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

/// How far `p` is from the segment `a`–`b`.
fn segment_distance(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let length2 = dx * dx + dy * dy;
    let t = if length2 == 0.0 { 0.0 } else { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / length2).clamp(0.0, 1.0) };
    distance(p, [a[0] + t * dx, a[1] + t * dy])
}

/// Whether the segments `a`–`b` and `c`–`d` cross or touch.
fn segments_cross(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let (d1, d2) = (cross(c, d, a), cross(c, d, b));
    let (d3, d4) = (cross(a, b, c), cross(a, b, d));
    if ((d1 > 0.0 && d2 < 0.0) || (d1 < 0.0 && d2 > 0.0)) && ((d3 > 0.0 && d4 < 0.0) || (d3 < 0.0 && d4 > 0.0)) {
        return true;
    }
    // Touching: an end on the other segment.
    segment_distance(a, c, d) == 0.0
        || segment_distance(b, c, d) == 0.0
        || segment_distance(c, a, b) == 0.0
        || segment_distance(d, a, b) == 0.0
}

/// How far apart the segments `a`–`b` and `c`–`d` are (0 where they cross).
fn segments_distance(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> f64 {
    if segments_cross(a, b, c, d) {
        return 0.0;
    }
    segment_distance(a, c, d)
        .min(segment_distance(b, c, d))
        .min(segment_distance(c, a, b))
        .min(segment_distance(d, a, b))
}

#[cfg(test)]
mod tests;
