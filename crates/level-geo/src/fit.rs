//! Cameras that fit geographic content into a padded viewport.

use glam::DVec2;

use crate::camera::{Camera, EdgeInsets, Viewport};
use crate::coords::{LngLat, LngLatBounds, MAX_ZOOM, MIN_ZOOM, MercatorPoint, TILE_SIZE, world_size};
use crate::math::{finite_clamp, wrap_degrees};

/// The unpitched camera that shows `bounds` as large as possible inside the viewport minus `padding`, rotated to
/// `bearing` (degrees), with zoom at most `max_zoom`.
///
/// - Zoom is `log₂ min((W − l − r) / (512·Δx), (H − t − b) / (512·Δy))` with Δ the extent in normalised Mercator,
///   clamped to `MIN_ZOOM..=max_zoom`.
/// - When rotated, Δ is the extent of the rotated rectangle, so its corners stay inside.
/// - Bounds with `west > east` cross the antimeridian and are fitted as the short box they describe (build them with
///   [`LngLatBounds::from_points`] to get the shorter span automatically).
/// - The returned camera has **zero padding**; asymmetric fit padding is honoured by offsetting the centre, so the
///   bounds are centred in the padded rectangle. To keep a camera's own content padding, pass
///   `camera.padding + fit_padding` and convert the result with [`Camera::with_padding_preserving_view`].
#[must_use]
pub fn fit_bounds(
    bounds: &LngLatBounds,
    viewport: &Viewport,
    padding: EdgeInsets,
    bearing: f64,
    max_zoom: f64,
) -> Camera {
    fit_mercator(&bounds.mercator_corners(), viewport, padding, bearing, max_zoom)
}

/// Like [`fit_bounds`], for a set of points: the fit uses the points' own rotated extent (tighter than their
/// bounding box when rotated), and longitudes take the shorter way round the world. Non-finite points are
/// ignored; `None` if no finite point remains.
#[must_use]
pub fn fit_points(
    points: &[LngLat],
    viewport: &Viewport,
    padding: EdgeInsets,
    bearing: f64,
    max_zoom: f64,
) -> Option<Camera> {
    let bounds = LngLatBounds::from_points(points.iter().copied())?;
    let west_x = (bounds.west + 180.0) / 360.0;
    let mercator: smallvec::SmallVec<[DVec2; 16]> = points
        .iter()
        .filter(|p| p.is_finite())
        .map(|p| DVec2::new(west_x + (p.lng - bounds.west).rem_euclid(360.0) / 360.0, p.to_mercator().y))
        .collect();
    Some(fit_mercator(&mercator, viewport, padding, bearing, max_zoom))
}

/// Fits unwrapped normalised Mercator points (at least one).
fn fit_mercator(points: &[DVec2], viewport: &Viewport, padding: EdgeInsets, bearing: f64, max_zoom: f64) -> Camera {
    let viewport = viewport.sanitized();
    let padding = padding.sanitized();
    let bearing = wrap_degrees(bearing);
    let max_zoom = finite_clamp(max_zoom, MIN_ZOOM, MAX_ZOOM, MAX_ZOOM);
    let (sin, cos) = bearing.to_radians().sin_cos();
    let origin = points.first().copied().unwrap_or(DVec2::splat(0.5));

    // The content's extent in screen orientation (Mercator units).
    let (mut min, mut max) = (DVec2::splat(f64::INFINITY), DVec2::splat(f64::NEG_INFINITY));
    for &p in points {
        let o = p - origin;
        let r = DVec2::new(cos * o.x + sin * o.y, -sin * o.x + cos * o.y);
        min = min.min(r);
        max = max.max(r);
    }
    let size = max - min;
    let available =
        DVec2::new(viewport.width - padding.horizontal(), viewport.height - padding.vertical()).max(DVec2::ONE);
    let fit =
        |avail: f64, extent: f64| if extent > 0.0 { (avail / (TILE_SIZE * extent)).log2() } else { f64::INFINITY };
    let zoom = fit(available.x, size.x).min(fit(available.y, size.y));
    let zoom = finite_clamp(zoom, MIN_ZOOM, max_zoom, max_zoom);

    // Centre the content in the padded rectangle: its midpoint must land on the padded centre, while an unpadded
    // camera's centre lands on the viewport centre.
    let mid = (min + max) / 2.0;
    let content = origin + DVec2::new(cos * mid.x - sin * mid.y, sin * mid.x + cos * mid.y);
    let shift = viewport.padded_center(&padding) - viewport.size() / 2.0;
    let shift = DVec2::new(cos * shift.x - sin * shift.y, sin * shift.x + cos * shift.y) / world_size(zoom);
    let center = MercatorPoint::from(content - shift);
    Camera { center: center.to_lng_lat().sanitized(), zoom, bearing, pitch: 0.0, padding: EdgeInsets::ZERO }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transform::Transform;

    const EPS: f64 = 1e-6;

    /// Projects points with the camera and returns their screen bounding box.
    fn screen_box(camera: Camera, viewport: Viewport, points: &[LngLat]) -> (DVec2, DVec2) {
        let t = Transform::new(camera, viewport);
        let (mut min, mut max) = (DVec2::splat(f64::INFINITY), DVec2::splat(f64::NEG_INFINITY));
        for &p in points {
            let s = t.project(p);
            min = min.min(s);
            max = max.max(s);
        }
        (min, max)
    }

    fn assert_fits(min: DVec2, max: DVec2, viewport: Viewport, pad: EdgeInsets) {
        let (left, top) = (pad.left, pad.top);
        let (right, bottom) = (viewport.width - pad.right, viewport.height - pad.bottom);
        assert!(
            min.x >= left - EPS && min.y >= top - EPS && max.x <= right + EPS && max.y <= bottom + EPS,
            "{min} {max}"
        );
        // Tight on one axis, centred on both.
        let tight_x = (min.x - left).abs() < EPS && (max.x - right).abs() < EPS;
        let tight_y = (min.y - top).abs() < EPS && (max.y - bottom).abs() < EPS;
        assert!(tight_x || tight_y, "not tight: {min} {max}");
        assert!(((min.x - left) - (right - max.x)).abs() < EPS && ((min.y - top) - (bottom - max.y)).abs() < EPS);
    }

    #[test]
    fn asymmetric_padding_fits_exactly() {
        let viewport = Viewport::new(412.0, 915.0, 2.625);
        let pad = EdgeInsets::new(120.0, 16.0, 214.0, 48.0);
        let bounds = LngLatBounds::from_edges(-122.72, 45.49, -122.64, 45.54);
        let camera = fit_bounds(&bounds, &viewport, pad, 0.0, 22.0);
        let corners =
            [bounds.sw(), bounds.ne(), LngLat::new(bounds.west, bounds.north), LngLat::new(bounds.east, bounds.south)];
        let (min, max) = screen_box(camera, viewport, &corners);
        assert_fits(min, max, viewport, pad);
        assert_eq!(camera.padding, EdgeInsets::ZERO);
    }

    #[test]
    fn rotated_extent() {
        let viewport = Viewport::new(800.0, 600.0, 1.0);
        let pad = EdgeInsets::new(10.0, 60.0, 30.0, 20.0);
        let bounds = LngLatBounds::from_edges(10.0, 40.0, 12.0, 41.0);
        let corners =
            [bounds.sw(), bounds.ne(), LngLat::new(bounds.west, bounds.north), LngLat::new(bounds.east, bounds.south)];
        for bearing in [30.0, 90.0, -135.0] {
            let camera = fit_bounds(&bounds, &viewport, pad, bearing, 22.0);
            assert!((camera.bearing - wrap_degrees(bearing)).abs() < 1e-12);
            let (min, max) = screen_box(camera, viewport, &corners);
            assert_fits(min, max, viewport, pad);
        }
    }

    #[test]
    fn points_rotated_and_across_antimeridian() {
        let viewport = Viewport::new(400.0, 400.0, 1.0);
        let points = [LngLat::new(179.5, -16.0), LngLat::new(-179.0, -17.0), LngLat::new(178.9, -18.2)];
        let camera = fit_points(&points, &viewport, EdgeInsets::uniform(20.0), 25.0, 22.0).unwrap();
        // The short way round: the camera sits near the antimeridian at a regional zoom, not over Africa at zoom 0.
        assert!(camera.center.lng.abs() > 178.0, "{camera:?}");
        assert!(camera.zoom > 5.0);
        let (min, max) = screen_box(camera, viewport, &points);
        assert_fits(min, max, viewport, EdgeInsets::uniform(20.0));

        let crossing = LngLatBounds::from_points(points).unwrap();
        let camera = fit_bounds(&crossing, &viewport, EdgeInsets::ZERO, 0.0, 22.0);
        assert!(camera.center.lng.abs() > 178.0 && camera.zoom > 5.0);
    }

    #[test]
    fn single_point_and_max_zoom() {
        let viewport = Viewport::new(400.0, 800.0, 1.0);
        let pad = EdgeInsets::new(0.0, 0.0, 400.0, 0.0);
        let p = LngLat::new(2.35, 48.85);
        let camera = fit_points(&[p, LngLat::new(f64::NAN, 1.0)], &viewport, pad, 0.0, 16.0).unwrap();
        assert_eq!(camera.zoom, 16.0);
        let s = Transform::new(camera, viewport).project(p);
        assert!((s - DVec2::new(200.0, 200.0)).length() < EPS, "{s}");
        assert!(fit_points(&[], &viewport, pad, 0.0, 16.0).is_none());
    }

    #[test]
    fn degenerate_inputs_stay_finite() {
        let camera = fit_bounds(
            &LngLatBounds::from_edges(f64::NAN, 1.0, f64::INFINITY, -1.0),
            &Viewport::new(0.0, f64::NAN, 1.0),
            EdgeInsets::uniform(1e9),
            f64::NAN,
            f64::NAN,
        );
        assert!(camera.is_finite(), "{camera:?}");
        // Padding larger than the viewport: zoom falls to the minimum, nothing breaks.
        let camera =
            fit_bounds(&LngLatBounds::WORLD, &Viewport::new(100.0, 100.0, 1.0), EdgeInsets::uniform(80.0), 0.0, 22.0);
        assert!(camera.is_finite() && camera.zoom == MIN_ZOOM);
    }
}
