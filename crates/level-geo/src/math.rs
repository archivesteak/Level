//! Small numeric helpers shared by the crate: sanitising, angle wrapping and rotations.

use glam::DVec2;

/// Coordinates and distances are clamped to this magnitude (logical px) before any maths, so extreme input can never
/// overflow into infinities.
pub(crate) const MAX_COORDINATE: f64 = 1.0e7;

/// Returns `value` if it is finite, otherwise `fallback`.
#[inline]
pub(crate) fn finite_or(value: f64, fallback: f64) -> f64 {
    if value.is_finite() { value } else { fallback }
}

/// Returns `value` clamped to `[min, max]`, or `fallback` if it is not finite.
#[inline]
pub(crate) fn finite_clamp(value: f64, min: f64, max: f64, fallback: f64) -> f64 {
    if value.is_finite() { value.clamp(min, max) } else { fallback }
}

/// Returns a finite point, clamped to [`MAX_COORDINATE`], or `None` if either component is not finite.
#[inline]
pub(crate) fn finite_point(p: DVec2) -> Option<DVec2> {
    p.is_finite().then(|| p.clamp(DVec2::splat(-MAX_COORDINATE), DVec2::splat(MAX_COORDINATE)))
}

/// Wraps an angle in degrees into `[-180, 180)`. Non-finite input gives 0.
///
/// ```
/// use level_geo::wrap_degrees;
/// assert_eq!(wrap_degrees(190.0), -170.0);
/// assert_eq!(wrap_degrees(180.0), -180.0);
/// assert_eq!(wrap_degrees(-540.0), -180.0);
/// ```
#[must_use]
pub fn wrap_degrees(degrees: f64) -> f64 {
    if !degrees.is_finite() {
        return 0.0;
    }
    // In-range values pass through bit-exact.
    if (-180.0..180.0).contains(&degrees) {
        return degrees;
    }
    let wrapped = (degrees + 180.0).rem_euclid(360.0) - 180.0;
    // `rem_euclid` may round up to exactly 360 for tiny negative inputs.
    if wrapped >= 180.0 { wrapped - 360.0 } else { wrapped }
}

/// The signed shortest rotation from `from` to `to`, in degrees, in `[-180, 180)`.
#[inline]
#[must_use]
pub fn shortest_angle_delta(from: f64, to: f64) -> f64 {
    wrap_degrees(to - from)
}

/// Linear interpolation.
#[inline]
pub(crate) fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

/// Converts seconds to a [`std::time::Duration`], saturating instead of panicking on negative, NaN or huge values.
#[inline]
pub(crate) fn duration_from_secs(seconds: f64) -> std::time::Duration {
    if seconds.is_nan() || seconds <= 0.0 {
        std::time::Duration::ZERO
    } else {
        std::time::Duration::try_from_secs_f64(seconds).unwrap_or(std::time::Duration::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_degrees_range() {
        for i in -2000..2000 {
            let d = f64::from(i) * 0.731;
            let w = wrap_degrees(d);
            assert!((-180.0..180.0).contains(&w), "{d} -> {w}");
            let k = (d - w) / 360.0;
            assert!((k - k.round()).abs() < 1e-9);
        }
        assert_eq!(wrap_degrees(-180.0 - 1e-17), -180.0);
        assert_eq!(wrap_degrees(f64::NAN), 0.0);
        assert_eq!(wrap_degrees(f64::INFINITY), 0.0);
        assert!((wrap_degrees(1e300)).is_finite());
    }

    #[test]
    fn shortest_delta() {
        assert_eq!(shortest_angle_delta(170.0, -170.0), 20.0);
        assert_eq!(shortest_angle_delta(-170.0, 170.0), -20.0);
        assert_eq!(shortest_angle_delta(10.0, 10.0), 0.0);
    }

    #[test]
    fn durations_saturate() {
        assert_eq!(duration_from_secs(-1.0), std::time::Duration::ZERO);
        assert_eq!(duration_from_secs(f64::NAN), std::time::Duration::ZERO);
        assert_eq!(duration_from_secs(f64::INFINITY), std::time::Duration::MAX);
        assert_eq!(duration_from_secs(1.5), std::time::Duration::from_millis(1500));
    }
}
