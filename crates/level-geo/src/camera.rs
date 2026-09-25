//! Camera state, viewport and constraints.

use std::ops::Add;

use glam::DVec2;

use crate::coords::{LngLat, LngLatBounds, MAX_ZOOM, MIN_ZOOM};
use crate::math::{finite_clamp, finite_or, lerp, wrap_degrees};

/// The steepest pitch the maths supports, in degrees. [`CameraConstraints`] default to a lower maximum.
pub const MAX_PITCH: f64 = 85.0;

/// The default maximum pitch, in degrees.
pub const DEFAULT_MAX_PITCH: f64 = 60.0;

/// The largest viewport side, in logical px. Larger values are clamped.
pub const MAX_VIEWPORT_SIZE: f64 = 16_384.0;

/// How far a camera's zoom may leave `MIN_ZOOM..=MAX_ZOOM` while a zoom gesture rubber-bands past a limit.
pub(crate) const ZOOM_OVERSHOOT: f64 = 1.0;

/// Insets from the viewport edges, in logical px. As camera padding they move the visual centre into the padded
/// area (for example above a bottom sheet); as fit padding they keep content away from the edges.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EdgeInsets {
    /// Inset from the top edge.
    pub top: f64,
    /// Inset from the right edge.
    pub right: f64,
    /// Inset from the bottom edge.
    pub bottom: f64,
    /// Inset from the left edge.
    pub left: f64,
}

impl EdgeInsets {
    /// No insets.
    pub const ZERO: Self = Self::uniform(0.0);

    /// Creates insets in CSS order: top, right, bottom, left.
    #[inline]
    #[must_use]
    pub const fn new(top: f64, right: f64, bottom: f64, left: f64) -> Self {
        Self { top, right, bottom, left }
    }

    /// The same inset on every side.
    #[inline]
    #[must_use]
    pub const fn uniform(inset: f64) -> Self {
        Self { top: inset, right: inset, bottom: inset, left: inset }
    }

    /// `left + right`.
    #[inline]
    #[must_use]
    pub fn horizontal(&self) -> f64 {
        self.left + self.right
    }

    /// `top + bottom`.
    #[inline]
    #[must_use]
    pub fn vertical(&self) -> f64 {
        self.top + self.bottom
    }

    /// Insets that are finite and non-negative: anything else becomes 0, and values are capped at
    /// [`MAX_VIEWPORT_SIZE`].
    #[must_use]
    pub fn sanitized(self) -> Self {
        let f = |v: f64| finite_clamp(v, 0.0, MAX_VIEWPORT_SIZE, 0.0);
        Self { top: f(self.top), right: f(self.right), bottom: f(self.bottom), left: f(self.left) }
    }

    /// Linear interpolation between two insets.
    #[must_use]
    pub fn lerp(self, other: Self, t: f64) -> Self {
        Self {
            top: lerp(self.top, other.top, t),
            right: lerp(self.right, other.right, t),
            bottom: lerp(self.bottom, other.bottom, t),
            left: lerp(self.left, other.left, t),
        }
    }
}

impl Add for EdgeInsets {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        Self {
            top: self.top + rhs.top,
            right: self.right + rhs.right,
            bottom: self.bottom + rhs.bottom,
            left: self.left + rhs.left,
        }
    }
}

/// The drawable area.
///
/// `width` and `height` are in logical px (dp on Android, points on iOS). `pixel_ratio` is physical px per logical
/// px; only the renderer and the Android fling physics (screen density) use it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    /// Width in logical px.
    pub width: f64,
    /// Height in logical px.
    pub height: f64,
    /// Physical px per logical px.
    pub pixel_ratio: f64,
}

impl Default for Viewport {
    fn default() -> Self {
        Self { width: 512.0, height: 512.0, pixel_ratio: 1.0 }
    }
}

impl Viewport {
    /// Creates a viewport.
    #[inline]
    #[must_use]
    pub const fn new(width: f64, height: f64, pixel_ratio: f64) -> Self {
        Self { width, height, pixel_ratio }
    }

    /// A usable viewport: sides are clamped to `1..=MAX_VIEWPORT_SIZE` (a zero-sized view during layout still gives
    /// finite maths) and the pixel ratio to `0.1..=16` (1 when not finite).
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            width: finite_clamp(self.width, 1.0, MAX_VIEWPORT_SIZE, 1.0),
            height: finite_clamp(self.height, 1.0, MAX_VIEWPORT_SIZE, 1.0),
            pixel_ratio: finite_clamp(self.pixel_ratio, 0.1, 16.0, 1.0),
        }
    }

    /// `(width, height)`.
    #[inline]
    #[must_use]
    pub const fn size(&self) -> DVec2 {
        DVec2::new(self.width, self.height)
    }

    /// The centre of a padded viewport: where a camera with this padding puts its centre on screen.
    #[must_use]
    pub fn padded_center(&self, padding: &EdgeInsets) -> DVec2 {
        DVec2::new(
            padding.left + (self.width - padding.horizontal()) / 2.0,
            padding.top + (self.height - padding.vertical()) / 2.0,
        )
    }
}

/// Where the map looks and how.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// The geographic point shown at the centre of the padded viewport.
    pub center: LngLat,
    /// Zoom level: the world is `512 · 2^zoom` logical px wide.
    pub zoom: f64,
    /// Compass direction of the top of the screen, in degrees clockwise from north.
    pub bearing: f64,
    /// Tilt away from looking straight down, in degrees.
    pub pitch: f64,
    /// Content padding: the visual centre sits at the centre of the padded area.
    pub padding: EdgeInsets,
}

impl Default for Camera {
    fn default() -> Self {
        Self::new(LngLat::new(0.0, 0.0), 0.0)
    }
}

impl Camera {
    /// A north-up, unpitched, unpadded camera.
    #[inline]
    #[must_use]
    pub const fn new(center: LngLat, zoom: f64) -> Self {
        Self { center, zoom, bearing: 0.0, pitch: 0.0, padding: EdgeInsets::ZERO }
    }

    /// This camera with another bearing.
    #[inline]
    #[must_use]
    pub const fn with_bearing(self, bearing: f64) -> Self {
        Self { bearing, ..self }
    }

    /// This camera with another pitch.
    #[inline]
    #[must_use]
    pub const fn with_pitch(self, pitch: f64) -> Self {
        Self { pitch, ..self }
    }

    /// This camera with another padding.
    #[inline]
    #[must_use]
    pub const fn with_padding(self, padding: EdgeInsets) -> Self {
        Self { padding, ..self }
    }

    /// Whether every field is finite.
    #[must_use]
    pub fn is_finite(&self) -> bool {
        let p = &self.padding;
        self.center.is_finite()
            && self.zoom.is_finite()
            && self.bearing.is_finite()
            && self.pitch.is_finite()
            && p.top.is_finite()
            && p.right.is_finite()
            && p.bottom.is_finite()
            && p.left.is_finite()
    }

    /// A camera the maths can always use: every field finite, longitude and bearing wrapped into `[-180, 180)`,
    /// latitude within ±[`MAX_LATITUDE`](crate::MAX_LATITUDE), zoom within `MIN_ZOOM − 1..=MAX_ZOOM + 1` (room for rubber-banding),
    /// pitch within `0..=MAX_PITCH`, padding non-negative. This does not apply [`CameraConstraints`].
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            center: self.center.sanitized(),
            zoom: finite_clamp(self.zoom, MIN_ZOOM - ZOOM_OVERSHOOT, MAX_ZOOM + ZOOM_OVERSHOOT, MIN_ZOOM),
            bearing: wrap_degrees(self.bearing),
            pitch: finite_clamp(self.pitch, 0.0, MAX_PITCH, 0.0),
            padding: self.padding.sanitized(),
        }
    }

    /// The same view described with different padding: the centre moves to the point currently shown at the new
    /// padded centre, so nothing on screen moves. Exact when unpitched; with pitch the perspective's vanishing
    /// point moves with the padding, so the view changes slightly.
    #[must_use]
    pub fn with_padding_preserving_view(self, padding: EdgeInsets, viewport: &Viewport) -> Self {
        let transform = crate::Transform::new(self, *viewport);
        let padding = padding.sanitized();
        let target = transform.viewport().padded_center(&padding);
        match transform.screen_to_mercator(target) {
            Some(center) => Self { center: center.to_lng_lat().sanitized(), padding, ..*transform.camera() },
            None => Self { padding, ..*transform.camera() },
        }
    }
}

/// Limits the camera must respect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraConstraints {
    /// Smallest zoom (default [`MIN_ZOOM`]).
    pub min_zoom: f64,
    /// Largest zoom (default [`MAX_ZOOM`]).
    pub max_zoom: f64,
    /// Smallest pitch in degrees (default 0).
    pub min_pitch: f64,
    /// Largest pitch in degrees (default [`DEFAULT_MAX_PITCH`]).
    pub max_pitch: f64,
    /// If set, the camera centre stays inside these bounds (antimeridian-crossing bounds work). This limits the
    /// camera *target*, like Google Maps' `setLatLngBoundsForCameraTarget`; the edges of the view may extend past.
    pub bounds: Option<LngLatBounds>,
}

impl Default for CameraConstraints {
    fn default() -> Self {
        Self { min_zoom: MIN_ZOOM, max_zoom: MAX_ZOOM, min_pitch: 0.0, max_pitch: DEFAULT_MAX_PITCH, bounds: None }
    }
}

impl CameraConstraints {
    /// Constraints that are internally consistent: limits are finite, inside the absolute ranges
    /// (`MIN_ZOOM..=MAX_ZOOM`, `0..=MAX_PITCH`), and ordered (swapped if reversed).
    #[must_use]
    pub fn sanitized(&self) -> Self {
        let mut min_zoom = finite_clamp(self.min_zoom, MIN_ZOOM, MAX_ZOOM, MIN_ZOOM);
        let mut max_zoom = finite_clamp(self.max_zoom, MIN_ZOOM, MAX_ZOOM, MAX_ZOOM);
        if min_zoom > max_zoom {
            std::mem::swap(&mut min_zoom, &mut max_zoom);
        }
        let mut min_pitch = finite_clamp(self.min_pitch, 0.0, MAX_PITCH, 0.0);
        let mut max_pitch = finite_clamp(self.max_pitch, 0.0, MAX_PITCH, DEFAULT_MAX_PITCH);
        if min_pitch > max_pitch {
            std::mem::swap(&mut min_pitch, &mut max_pitch);
        }
        Self { min_zoom, max_zoom, min_pitch, max_pitch, bounds: self.bounds.map(LngLatBounds::sanitized) }
    }

    /// Clamps a zoom level into `min_zoom..=max_zoom` (non-finite gives `min_zoom`).
    #[must_use]
    pub fn clamp_zoom(&self, zoom: f64) -> f64 {
        let c = self.sanitized();
        finite_clamp(zoom, c.min_zoom, c.max_zoom, c.min_zoom)
    }

    /// Applies the constraints: the camera is sanitised (see [`Camera::sanitized`]), then zoom, pitch and the
    /// centre are clamped.
    #[must_use]
    pub fn constrain(&self, camera: Camera) -> Camera {
        self.constrain_with_zoom_overshoot(camera, false)
    }

    /// Like [`constrain`](Self::constrain), but when `allow_zoom_overshoot` is set the zoom may exceed the limits
    /// by up to one level (for rubber-banding gestures).
    pub(crate) fn constrain_with_zoom_overshoot(&self, camera: Camera, allow_zoom_overshoot: bool) -> Camera {
        let c = self.sanitized();
        let mut camera = camera.sanitized();
        let slack = if allow_zoom_overshoot { ZOOM_OVERSHOOT } else { 0.0 };
        camera.zoom = camera.zoom.clamp(c.min_zoom - slack, c.max_zoom + slack);
        camera.pitch = camera.pitch.clamp(c.min_pitch, c.max_pitch);
        if let Some(bounds) = c.bounds {
            camera.center = clamp_to_bounds(camera.center, &bounds);
        }
        camera
    }
}

/// Moves a (sanitised) position to the nearest point of the bounds, measuring longitude the short way round.
fn clamp_to_bounds(p: LngLat, bounds: &LngLatBounds) -> LngLat {
    let lat = p.lat.clamp(bounds.south, bounds.north);
    let span = bounds.lng_span();
    if span >= 360.0 {
        return LngLat::new(p.lng, lat);
    }
    let east_of_west = (p.lng - bounds.west).rem_euclid(360.0);
    let lng = if east_of_west <= span {
        p.lng
    } else {
        // Outside: snap to whichever edge is nearer.
        let past_east = east_of_west - span;
        let before_west = 360.0 - east_of_west;
        if past_east <= before_west { bounds.west + span } else { bounds.west }
    };
    LngLat::new(wrap_degrees(lng), finite_or(lat, 0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coords::MAX_LATITUDE;

    #[test]
    fn camera_sanitize() {
        let c = Camera {
            center: LngLat::new(f64::NAN, 1e9),
            zoom: f64::INFINITY,
            bearing: 370.0,
            pitch: -5.0,
            padding: EdgeInsets::new(f64::NAN, -1.0, 1e30, 3.0),
        }
        .sanitized();
        assert!(c.is_finite());
        assert_eq!(c.center, LngLat::new(0.0, MAX_LATITUDE));
        assert_eq!(c.zoom, MIN_ZOOM);
        assert!((c.bearing - 10.0).abs() < 1e-12);
        assert_eq!(c.pitch, 0.0);
        assert_eq!(c.padding, EdgeInsets::new(0.0, 0.0, MAX_VIEWPORT_SIZE, 3.0));
    }

    #[test]
    fn constraints_clamp() {
        let k = CameraConstraints { min_zoom: 3.0, max_zoom: 10.0, ..Default::default() };
        let c = k.constrain(Camera::new(LngLat::new(0.0, 0.0), 12.0).with_pitch(75.0));
        assert_eq!((c.zoom, c.pitch), (10.0, DEFAULT_MAX_PITCH));
        assert_eq!(k.constrain_with_zoom_overshoot(Camera::new(LngLat::default(), 10.5), true).zoom, 10.5);
        assert_eq!(k.constrain_with_zoom_overshoot(Camera::new(LngLat::default(), 12.5), true).zoom, 11.0);
        let reversed = CameraConstraints { min_zoom: 9.0, max_zoom: 2.0, min_pitch: f64::NAN, ..Default::default() };
        let s = reversed.sanitized();
        assert_eq!((s.min_zoom, s.max_zoom, s.min_pitch), (2.0, 9.0, 0.0));
    }

    #[test]
    fn constraints_bounds_across_antimeridian() {
        let k = CameraConstraints {
            bounds: Some(LngLatBounds::from_edges(170.0, -10.0, -170.0, 10.0)),
            ..Default::default()
        };
        let inside = k.constrain(Camera::new(LngLat::new(179.0, 5.0), 5.0));
        assert_eq!(inside.center, LngLat::new(179.0, 5.0));
        let east = k.constrain(Camera::new(LngLat::new(-160.0, 20.0), 5.0));
        assert!((east.center.lng + 170.0).abs() < 1e-9 && east.center.lat == 10.0);
        let west = k.constrain(Camera::new(LngLat::new(160.0, -20.0), 5.0));
        assert!((west.center.lng - 170.0).abs() < 1e-9 && west.center.lat == -10.0);
    }

    #[test]
    fn padding_helpers() {
        let v = Viewport::new(400.0, 800.0, 2.0);
        let p = EdgeInsets::new(100.0, 0.0, 300.0, 50.0);
        assert_eq!(v.padded_center(&p), DVec2::new(225.0, 300.0));
        assert_eq!(p + EdgeInsets::uniform(1.0), EdgeInsets::new(101.0, 1.0, 301.0, 51.0));
        assert_eq!(EdgeInsets::ZERO.lerp(p, 0.5), EdgeInsets::new(50.0, 0.0, 150.0, 25.0));
        assert_eq!(Viewport::new(0.0, f64::NAN, -1.0).sanitized(), Viewport::new(1.0, 1.0, 0.1));
    }
}
