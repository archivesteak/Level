//! Geographic and Web Mercator coordinates.

use std::f64::consts::PI;

use glam::DVec2;

use crate::math::{finite_clamp, finite_or, wrap_degrees};

/// Size of one tile at integer zoom, in logical px. The world is `TILE_SIZE · 2^zoom` logical px wide.
pub const TILE_SIZE: f64 = 512.0;

/// The smallest camera zoom.
pub const MIN_ZOOM: f64 = 0.0;

/// The largest camera zoom.
pub const MAX_ZOOM: f64 = 22.0;

/// The latitude where Web Mercator becomes square: `atan(sinh(π))`, in degrees. Latitudes are clamped to ±this.
pub const MAX_LATITUDE: f64 = 85.051_128_779_806_6;

/// The WGS 84 equatorial radius, in metres (the Web Mercator sphere).
pub const EARTH_RADIUS_M: f64 = 6_378_137.0;

/// The Web Mercator equator length, in metres.
pub const EARTH_CIRCUMFERENCE_M: f64 = 2.0 * PI * EARTH_RADIUS_M;

/// World width in logical px at `zoom`: `TILE_SIZE · 2^zoom`.
#[inline]
#[must_use]
pub fn world_size(zoom: f64) -> f64 {
    TILE_SIZE * zoom.exp2()
}

/// Ground resolution in metres per logical px at `latitude` (degrees) and `zoom`.
#[must_use]
pub fn meters_per_pixel(latitude: f64, zoom: f64) -> f64 {
    let lat = finite_clamp(latitude, -MAX_LATITUDE, MAX_LATITUDE, 0.0);
    let zoom = finite_or(zoom, 0.0);
    EARTH_CIRCUMFERENCE_M * lat.to_radians().cos() / world_size(zoom)
}

/// A geographic position: longitude and latitude in degrees (WGS 84).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LngLat {
    /// Longitude in degrees, east positive.
    pub lng: f64,
    /// Latitude in degrees, north positive.
    pub lat: f64,
}

impl LngLat {
    /// Creates a position from longitude and latitude in degrees.
    #[inline]
    #[must_use]
    pub const fn new(lng: f64, lat: f64) -> Self {
        Self { lng, lat }
    }

    /// Whether both components are finite.
    #[inline]
    #[must_use]
    pub fn is_finite(self) -> bool {
        self.lng.is_finite() && self.lat.is_finite()
    }

    /// The same position with longitude wrapped into `[-180, 180)`.
    #[inline]
    #[must_use]
    pub fn wrapped(self) -> Self {
        Self { lng: wrap_degrees(self.lng), lat: self.lat }
    }

    /// A finite, canonical position: non-finite components become 0, longitude is wrapped into `[-180, 180)` and
    /// latitude is clamped to ±[`MAX_LATITUDE`].
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self { lng: wrap_degrees(self.lng), lat: finite_clamp(self.lat, -MAX_LATITUDE, MAX_LATITUDE, 0.0) }
    }

    /// Projects to normalised Web Mercator. Latitude is clamped to ±[`MAX_LATITUDE`]; longitude is not wrapped, so
    /// `lng = 190` gives `x ≈ 1.028`.
    #[must_use]
    pub fn to_mercator(self) -> MercatorPoint {
        MercatorPoint::from_lng_lat(self)
    }
}

impl From<MercatorPoint> for LngLat {
    #[inline]
    fn from(p: MercatorPoint) -> Self {
        p.to_lng_lat()
    }
}

/// A point in normalised Web Mercator: `x` runs 0..1 west to east from the antimeridian, `y` runs 0..1 **north to
/// south** from [`MAX_LATITUDE`].
///
/// `x` outside 0..1 denotes a horizontal world copy; `y` outside 0..1 lies beyond the poles.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MercatorPoint {
    /// West to east, 0..1 across one world.
    pub x: f64,
    /// North to south, 0..1 from +[`MAX_LATITUDE`] to −[`MAX_LATITUDE`].
    pub y: f64,
}

impl MercatorPoint {
    /// Creates a point from normalised coordinates.
    #[inline]
    #[must_use]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    /// Projects a geographic position. Latitude is clamped to ±[`MAX_LATITUDE`]; longitude is not wrapped.
    #[must_use]
    pub fn from_lng_lat(p: LngLat) -> Self {
        let lat = p.lat.clamp(-MAX_LATITUDE, MAX_LATITUDE).to_radians();
        Self { x: (p.lng + 180.0) / 360.0, y: 0.5 - lat.tan().asinh() / (2.0 * PI) }
    }

    /// Unprojects to a geographic position. Longitude is not wrapped (a world copy keeps its offset); latitude
    /// saturates at ±90° for points beyond the Mercator square.
    #[must_use]
    pub fn to_lng_lat(self) -> LngLat {
        LngLat { lng: self.x * 360.0 - 180.0, lat: (PI * (1.0 - 2.0 * self.y)).sinh().atan().to_degrees() }
    }

    /// The point as a vector.
    #[inline]
    #[must_use]
    pub const fn to_dvec2(self) -> DVec2 {
        DVec2::new(self.x, self.y)
    }

    /// The same point in the primary world copy: `x` wrapped into `[0, 1)`.
    #[must_use]
    pub fn wrapped(self) -> Self {
        let x = self.x.rem_euclid(1.0);
        Self { x: if x >= 1.0 { 0.0 } else { x }, y: self.y }
    }

    /// Whether both components are finite.
    #[inline]
    #[must_use]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

impl From<DVec2> for MercatorPoint {
    #[inline]
    fn from(v: DVec2) -> Self {
        Self { x: v.x, y: v.y }
    }
}

impl From<MercatorPoint> for DVec2 {
    #[inline]
    fn from(p: MercatorPoint) -> Self {
        p.to_dvec2()
    }
}

impl From<LngLat> for MercatorPoint {
    #[inline]
    fn from(p: LngLat) -> Self {
        Self::from_lng_lat(p)
    }
}

/// A geographic rectangle.
///
/// Longitudes run eastward from `west` to `east`. When `west > east` the rectangle crosses the antimeridian: for
/// example `west = 170, east = -170` is 20° wide. `west = -180, east = 180` covers every longitude.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LngLatBounds {
    /// Western edge, degrees.
    pub west: f64,
    /// Southern edge, degrees.
    pub south: f64,
    /// Eastern edge, degrees.
    pub east: f64,
    /// Northern edge, degrees.
    pub north: f64,
}

impl Default for LngLatBounds {
    fn default() -> Self {
        Self::WORLD
    }
}

impl LngLatBounds {
    /// The whole Web Mercator world.
    pub const WORLD: Self = Self { west: -180.0, south: -MAX_LATITUDE, east: 180.0, north: MAX_LATITUDE };

    /// Creates bounds from the south-west and north-east corners.
    #[inline]
    #[must_use]
    pub const fn new(sw: LngLat, ne: LngLat) -> Self {
        Self { west: sw.lng, south: sw.lat, east: ne.lng, north: ne.lat }
    }

    /// Creates bounds from edges in degrees.
    #[inline]
    #[must_use]
    pub const fn from_edges(west: f64, south: f64, east: f64, north: f64) -> Self {
        Self { west, south, east, north }
    }

    /// The smallest bounds containing every finite point, or `None` if there is none.
    ///
    /// Longitudes take the **shorter** way round: points at 179° and −179° give a 2° box across the antimeridian
    /// (`west = 179, east = -179`), not a 358° one.
    #[must_use]
    pub fn from_points<I: IntoIterator<Item = LngLat>>(points: I) -> Option<Self> {
        let mut lngs: Vec<f64> = Vec::new();
        let (mut south, mut north) = (f64::INFINITY, f64::NEG_INFINITY);
        for p in points.into_iter().filter(|p| p.is_finite()) {
            let lat = p.lat.clamp(-MAX_LATITUDE, MAX_LATITUDE);
            south = south.min(lat);
            north = north.max(lat);
            lngs.push(wrap_degrees(p.lng));
        }
        if lngs.is_empty() {
            return None;
        }
        lngs.sort_unstable_by(f64::total_cmp);
        // The box is the complement of the largest empty arc between consecutive longitudes.
        let first = lngs[0];
        let last = lngs[lngs.len() - 1];
        let mut best_gap = first + 360.0 - last;
        let (mut west, mut east) = (first, last);
        for pair in lngs.windows(2) {
            let gap = pair[1] - pair[0];
            if gap > best_gap {
                best_gap = gap;
                west = pair[1];
                east = pair[0];
            }
        }
        Some(Self { west, south, east, north })
    }

    /// Bounds with finite, ordered edges: non-finite edges become the world's, latitudes are clamped to
    /// ±[`MAX_LATITUDE`] and swapped if reversed, and a span of 360° or more becomes `[-180, 180]`.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let mut south = finite_clamp(self.south, -MAX_LATITUDE, MAX_LATITUDE, -MAX_LATITUDE);
        let mut north = finite_clamp(self.north, -MAX_LATITUDE, MAX_LATITUDE, MAX_LATITUDE);
        if south > north {
            std::mem::swap(&mut south, &mut north);
        }
        if !self.west.is_finite() || !self.east.is_finite() || self.east - self.west >= 360.0 {
            return Self { west: -180.0, south, east: 180.0, north };
        }
        Self { west: self.west, south, east: self.east, north }
    }

    /// South-west corner.
    #[inline]
    #[must_use]
    pub const fn sw(&self) -> LngLat {
        LngLat::new(self.west, self.south)
    }

    /// North-east corner.
    #[inline]
    #[must_use]
    pub const fn ne(&self) -> LngLat {
        LngLat::new(self.east, self.north)
    }

    /// Whether the box crosses the antimeridian (`west > east`).
    #[inline]
    #[must_use]
    pub fn crosses_antimeridian(&self) -> bool {
        self.west > self.east
    }

    /// Eastward width in degrees, in `[0, 360]`.
    #[must_use]
    pub fn lng_span(&self) -> f64 {
        let span = if self.west <= self.east { self.east - self.west } else { self.east - self.west + 360.0 };
        finite_clamp(span, 0.0, 360.0, 360.0)
    }

    /// The centre in Web Mercator (so the visual centre of the box on the map), with longitude wrapped.
    #[must_use]
    pub fn center(&self) -> LngLat {
        let b = self.sanitized();
        let lng = wrap_degrees(b.west + b.lng_span() / 2.0);
        let y = (LngLat::new(0.0, b.north).to_mercator().y + LngLat::new(0.0, b.south).to_mercator().y) / 2.0;
        LngLat::new(lng, MercatorPoint::new(0.0, y).to_lng_lat().lat)
    }

    /// Whether the box contains `p` (edges inclusive), taking the antimeridian into account.
    #[must_use]
    pub fn contains(&self, p: LngLat) -> bool {
        if !p.is_finite() || p.lat < self.south || p.lat > self.north {
            return false;
        }
        let span = self.lng_span();
        span >= 360.0 || (p.lng - self.west).rem_euclid(360.0) <= span
    }

    /// The four corners in normalised Mercator, with `x` unwrapped so the box is contiguous (`east` may be > 1):
    /// north-west, north-east, south-east, south-west.
    pub(crate) fn mercator_corners(&self) -> [DVec2; 4] {
        let b = self.sanitized();
        let x0 = (b.west + 180.0) / 360.0;
        let x1 = x0 + b.lng_span() / 360.0;
        let y0 = LngLat::new(0.0, b.north).to_mercator().y;
        let y1 = LngLat::new(0.0, b.south).to_mercator().y;
        [DVec2::new(x0, y0), DVec2::new(x1, y0), DVec2::new(x1, y1), DVec2::new(x0, y1)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_latitude_is_square() {
        assert!((PI.sinh().atan().to_degrees() - MAX_LATITUDE).abs() < 1e-12);
        assert!(LngLat::new(0.0, MAX_LATITUDE).to_mercator().y.abs() < 1e-12);
        assert!((LngLat::new(0.0, -MAX_LATITUDE).to_mercator().y - 1.0).abs() < 1e-12);
    }

    #[test]
    fn mercator_round_trip() {
        for i in -36..=36 {
            for j in -17..=17 {
                let p = LngLat::new(f64::from(i) * 5.0, f64::from(j) * 5.0);
                let q = p.to_mercator().to_lng_lat();
                assert!((p.lng - q.lng).abs() < 1e-12 && (p.lat - q.lat).abs() < 1e-10, "{p:?} {q:?}");
            }
        }
        let m = LngLat::new(0.0, 0.0).to_mercator();
        assert_eq!(m, MercatorPoint::new(0.5, 0.5));
        assert_eq!(LngLat::new(-180.0, 0.0).to_mercator().x, 0.0);
        // Beyond the poles, latitude clamps.
        assert_eq!(LngLat::new(0.0, 90.0).to_mercator().y, LngLat::new(0.0, MAX_LATITUDE).to_mercator().y);
    }

    #[test]
    fn sanitize() {
        let p = LngLat::new(f64::NAN, f64::INFINITY).sanitized();
        assert_eq!(p, LngLat::new(0.0, 0.0));
        let p = LngLat::new(540.0, 95.0).sanitized();
        assert_eq!(p, LngLat::new(-180.0, MAX_LATITUDE));
        assert_eq!(MercatorPoint::new(-0.25, 0.5).wrapped(), MercatorPoint::new(0.75, 0.5));
    }

    #[test]
    fn bounds_from_points_shorter_arc() {
        let b = LngLatBounds::from_points([LngLat::new(179.0, 1.0), LngLat::new(-179.0, -1.0)]).unwrap();
        assert_eq!((b.west, b.east), (179.0, -179.0));
        assert!(b.crosses_antimeridian());
        assert!((b.lng_span() - 2.0).abs() < 1e-12);
        assert!(b.contains(LngLat::new(180.0, 0.0)));
        assert!(!b.contains(LngLat::new(0.0, 0.0)));
        assert!((b.center().lng + 180.0).abs() < 1e-9);

        let b = LngLatBounds::from_points([LngLat::new(-10.0, 0.0), LngLat::new(10.0, 5.0), LngLat::new(0.0, 2.0)])
            .unwrap();
        assert_eq!((b.west, b.south, b.east, b.north), (-10.0, 0.0, 10.0, 5.0));
        assert!(!b.crosses_antimeridian());

        assert!(LngLatBounds::from_points([LngLat::new(f64::NAN, 0.0)]).is_none());
        let single = LngLatBounds::from_points([LngLat::new(3.0, 4.0)]).unwrap();
        assert_eq!(single.lng_span(), 0.0);
    }

    #[test]
    fn bounds_sanitize_and_span() {
        let b = LngLatBounds::from_edges(f64::NAN, 50.0, 10.0, -50.0).sanitized();
        assert_eq!(b, LngLatBounds::from_edges(-180.0, -50.0, 180.0, 50.0));
        assert_eq!(LngLatBounds::WORLD.lng_span(), 360.0);
        assert_eq!(LngLatBounds::from_edges(170.0, 0.0, -170.0, 1.0).lng_span(), 20.0);
        assert!(LngLatBounds::WORLD.contains(LngLat::new(-180.0, 0.0)));
        let c = LngLatBounds::from_edges(-10.0, -10.0, 10.0, 10.0).center();
        assert!(c.lng.abs() < 1e-12 && c.lat.abs() < 1e-12);
    }

    #[test]
    fn resolution() {
        let m = meters_per_pixel(0.0, 0.0);
        assert!((m - EARTH_CIRCUMFERENCE_M / 512.0).abs() < 1e-6);
        assert!((meters_per_pixel(60.0, 1.0) - m / 4.0).abs() < 1e-6);
        assert!(meters_per_pixel(f64::NAN, f64::NAN).is_finite());
    }
}
