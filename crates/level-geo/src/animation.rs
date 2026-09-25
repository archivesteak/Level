//! Camera animations sampled by absolute elapsed time: ease (optionally around a fixed screen point) and fly.

use std::time::Duration;

use glam::DVec2;

use crate::camera::{Camera, Viewport};
use crate::coords::{MercatorPoint, world_size};
use crate::easing::Easing;
use crate::math::{duration_from_secs, lerp, shortest_angle_delta, wrap_degrees};
use crate::transform::Transform;

/// The van Wijk–Nuij curvature ρ for [`CameraAnimation::fly`]: how far a flight zooms out.
pub const FLY_RHO: f64 = 1.42;

/// The average speed of a flight, in screenfuls per second along the path: the default duration is
/// `1000 · S / FLY_SPEED` ms, clamped to [`FLY_MIN_DURATION`]..=[`FLY_MAX_DURATION`].
pub const FLY_SPEED: f64 = 1.2;

/// The shortest default flight.
pub const FLY_MIN_DURATION: Duration = Duration::from_millis(400);

/// The longest default flight.
pub const FLY_MAX_DURATION: Duration = Duration::from_millis(2000);

/// The default duration of an eased camera change when its easing has no natural duration.
pub const DEFAULT_EASE_DURATION: Duration = Duration::from_millis(300);

/// Options for an eased camera change ([`CameraController::ease_to`](crate::CameraController::ease_to)).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EaseOptions {
    /// Duration; `None` uses the easing's natural duration (springs) or [`DEFAULT_EASE_DURATION`].
    pub duration: Option<Duration>,
    /// Timing curve; `None` uses the platform default from the gesture configuration.
    pub easing: Option<Easing>,
    /// A screen point (logical px) whose ground point stays put while zoom, bearing and pitch change: the target's
    /// centre is then ignored and derived from it.
    pub around: Option<DVec2>,
}

/// Options for a flight ([`CameraController::fly_to`](crate::CameraController::fly_to)).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FlyOptions {
    /// Duration; `None` derives it from the path length (see [`FLY_SPEED`]).
    pub duration: Option<Duration>,
    /// Timing curve applied to the path parameter; `None` uses [`Easing::STANDARD`].
    pub easing: Option<Easing>,
}

/// A camera animation from one camera to another, sampled by absolute elapsed time.
///
/// Sampling never accumulates per-frame steps, so dropped or uneven frames cannot change the path. The first sample
/// (`elapsed = 0`) is exactly the start camera and every sample at or after the duration is exactly the target.
#[derive(Clone, Debug)]
pub struct CameraAnimation {
    from: Camera,
    to: Camera,
    duration: Duration,
    easing: Easing,
    path: Path,
}

#[derive(Clone, Copy, Debug)]
enum Path {
    /// Centre moves linearly in Mercator, the short way round the world.
    Ease { start: DVec2, delta: DVec2 },
    /// The ground point `anchor` stays under the screen point `screen`.
    Around { anchor: MercatorPoint, screen: DVec2, viewport: Viewport },
    /// Van Wijk–Nuij optimal path.
    Fly(Flight),
}

/// A precomputed van Wijk & Nuij (2003) flight, following d3-interpolate's `interpolateZoom`.
#[derive(Clone, Copy, Debug)]
struct Flight {
    start: DVec2,
    delta: DVec2,
    /// Total path length S.
    length: f64,
    shape: FlightShape,
}

#[derive(Clone, Copy, Debug)]
enum FlightShape {
    /// General case: `w0/(ρ²u₁)` and `r₀`.
    Curve { scale: f64, r0: f64 },
    /// Centres (nearly) coincide: pure zoom, `w(s) = w₀·e^(kρs)`.
    ZoomOnly { k: f64 },
}

impl CameraAnimation {
    /// Eases from `from` to `to`: the centre moves linearly in Mercator (the short way across the antimeridian), zoom
    /// linearly (so scale changes geometrically), bearing along the shorter arc, pitch and padding linearly.
    #[must_use]
    pub fn ease(from: Camera, to: Camera, duration: Duration, easing: Easing) -> Self {
        let (from, to) = (from.sanitized(), to.sanitized());
        let start = from.center.to_mercator().to_dvec2();
        let delta = shortest(start, to.center.to_mercator().to_dvec2());
        Self { from, to, duration, easing, path: Path::Ease { start, delta } }
    }

    /// Eases zoom, bearing, pitch and padding from `from` towards `to` while the ground point under the screen
    /// point `around` stays there (the "zoom around the tap" of double-tap zoom). `to.center` is ignored: the
    /// target centre follows from the anchor. Falls back to [`ease`](Self::ease) if `around` is not over the ground.
    #[must_use]
    pub fn ease_around(
        from: Camera,
        to: Camera,
        around: DVec2,
        viewport: &Viewport,
        duration: Duration,
        easing: Easing,
    ) -> Self {
        let (from, to, viewport) = (from.sanitized(), to.sanitized(), viewport.sanitized());
        let Some(anchor) = Transform::new(from, viewport).screen_to_mercator(around) else {
            return Self::ease(from, to, duration, easing);
        };
        let mut animation =
            Self { from, to, duration, easing, path: Path::Around { anchor, screen: around, viewport } };
        animation.to = animation.camera_at(1.0);
        animation
    }

    /// Flies from `from` to `to` along the van Wijk–Nuij optimal path (ρ = [`FLY_RHO`]): zooming out, travelling,
    /// then zooming in, so long jumps stay legible. Bearing, pitch and padding follow the eased time linearly.
    ///
    /// With `w = viewport.width / (512·2^zoom)` (the view's width in normalised Mercator) and `u₁` the distance
    /// between the centres, `bᵢ = (w₁² − w₀² ± ρ⁴u₁²) / (2wᵢρ²u₁)`, `rᵢ = ln(√(bᵢ² + 1) − bᵢ) = −asinh(bᵢ)`,
    /// `S = (r₁ − r₀)/ρ`, and at path parameter `s`:
    /// `u(s) = w₀/(ρ²u₁) · sinh(ρs) / cosh(ρs + r₀)` (the paper's `cosh r₀·tanh(ρs + r₀) − sinh r₀`, rewritten
    /// without cancellation) and `w(s) = w₀·cosh r₀ / cosh(ρs + r₀)`. When the centres coincide,
    /// `S = |ln(w₁/w₀)|/ρ`; when nothing but bearing, pitch or padding changes this is a plain ease.
    ///
    /// `duration: None` gives `clamp(1000·S/1.2 ms, 400 ms, 2 s)`. The easing is applied to `s`.
    #[must_use]
    pub fn fly(from: Camera, to: Camera, viewport: &Viewport, duration: Option<Duration>, easing: Easing) -> Self {
        let (from, to, viewport) = (from.sanitized(), to.sanitized(), viewport.sanitized());
        let rho = FLY_RHO;
        let rho2 = rho * rho;
        let w0 = viewport.width / world_size(from.zoom);
        let w1 = viewport.width / world_size(to.zoom);
        let start = from.center.to_mercator().to_dvec2();
        let delta = shortest(start, to.center.to_mercator().to_dvec2());
        let u1 = delta.length();

        let (length, shape) = if u1 <= 1e-9 * w0.max(w1) {
            let ratio = (w1 / w0).ln();
            if ratio.abs() < 1e-9 {
                return Self::ease(from, to, duration.unwrap_or(FLY_MIN_DURATION), easing);
            }
            (ratio.abs() / rho, FlightShape::ZoomOnly { k: ratio.signum() })
        } else {
            let b0 = (w1 * w1 - w0 * w0 + rho2 * rho2 * u1 * u1) / (2.0 * w0 * rho2 * u1);
            let b1 = (w1 * w1 - w0 * w0 - rho2 * rho2 * u1 * u1) / (2.0 * w1 * rho2 * u1);
            let (r0, r1) = (-b0.asinh(), -b1.asinh());
            ((r1 - r0) / rho, FlightShape::Curve { scale: w0 / (rho2 * u1), r0 })
        };
        if !length.is_finite() || length <= 0.0 {
            return Self::ease(from, to, duration.unwrap_or(FLY_MIN_DURATION), easing);
        }
        let duration = duration
            .unwrap_or_else(|| duration_from_secs(length / FLY_SPEED).clamp(FLY_MIN_DURATION, FLY_MAX_DURATION));
        let flight = Flight { start, delta, length, shape };
        Self { from, to, duration, easing, path: Path::Fly(flight) }
    }

    /// The start camera (sanitised).
    #[must_use]
    pub fn from(&self) -> &Camera {
        &self.from
    }

    /// The final camera (sanitised; for [`ease_around`](Self::ease_around), with the derived centre).
    #[must_use]
    pub fn to(&self) -> &Camera {
        &self.to
    }

    /// The animation's duration.
    #[must_use]
    pub fn duration(&self) -> Duration {
        self.duration
    }

    /// The camera `elapsed` after the start, and whether the animation has finished.
    #[must_use]
    pub fn sample(&self, elapsed: Duration) -> (Camera, bool) {
        if elapsed >= self.duration {
            return (self.to, true);
        }
        if elapsed.is_zero() {
            return (self.from, false);
        }
        (self.camera_at(self.easing.ease(elapsed.as_secs_f64() / self.duration.as_secs_f64())), false)
    }

    /// The camera at eased progress `e`.
    fn camera_at(&self, e: f64) -> Camera {
        let (from, to) = (&self.from, &self.to);
        let mut camera = Camera {
            center: from.center,
            zoom: lerp(from.zoom, to.zoom, e),
            bearing: wrap_degrees(from.bearing + shortest_angle_delta(from.bearing, to.bearing) * e),
            pitch: lerp(from.pitch, to.pitch, e),
            padding: from.padding.lerp(to.padding, e),
        };
        match self.path {
            Path::Ease { start, delta } => camera.center = MercatorPoint::from(start + delta * e).to_lng_lat(),
            Path::Around { anchor, screen, viewport } => {
                if let Some(center) = Transform::new(camera, viewport).center_for(anchor, screen) {
                    camera.center = center.to_lng_lat();
                }
            }
            Path::Fly(flight) => {
                let (u, zoom_offset) = flight.at(e * flight.length);
                camera.center = MercatorPoint::from(flight.start + flight.delta * u).to_lng_lat();
                camera.zoom = from.zoom + zoom_offset;
            }
        }
        camera.sanitized()
    }
}

impl Flight {
    /// Fraction of the way along the ground path, and zoom change relative to the start, at path parameter `s`.
    fn at(&self, s: f64) -> (f64, f64) {
        let rho = FLY_RHO;
        match self.shape {
            FlightShape::Curve { scale, r0 } => {
                let q = rho * s + r0;
                let u = scale * (rho * s).sinh() / q.cosh();
                // zoom = z₀ + log₂(w₀ / w(s)) = z₀ + log₂(cosh(ρs + r₀) / cosh r₀), computed without overflow.
                (u, (log_cosh(q) - log_cosh(r0)) / std::f64::consts::LN_2)
            }
            FlightShape::ZoomOnly { k } => (s / self.length, -k * rho * s / std::f64::consts::LN_2),
        }
    }
}

/// `ln(cosh(x))` without overflow.
fn log_cosh(x: f64) -> f64 {
    let a = x.abs();
    a + (-2.0 * a).exp().ln_1p() - std::f64::consts::LN_2
}

/// `to − from`, with `x` wrapped to the shorter way round the world.
fn shortest(from: DVec2, to: DVec2) -> DVec2 {
    let mut d = to - from;
    d.x -= (d.x + 0.5).floor();
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::EdgeInsets;
    use crate::coords::LngLat;

    const VIEWPORT: Viewport = Viewport::new(412.0, 915.0, 2.625);

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn ease_starts_and_ends_exactly() {
        let from = Camera::new(LngLat::new(-122.68, 45.52), 12.0).with_bearing(10.0);
        let to = Camera::new(LngLat::new(-122.60, 45.50), 15.5)
            .with_bearing(-30.0)
            .with_pitch(40.0)
            .with_padding(EdgeInsets::new(0.0, 0.0, 200.0, 0.0));
        for easing in [Easing::Linear, Easing::EMPHASIZED_DECELERATE, Easing::SPRING] {
            let a = CameraAnimation::ease(from, to, ms(300), easing);
            assert_eq!(a.sample(Duration::ZERO), (from.sanitized(), false));
            assert_eq!(a.sample(ms(300)), (to.sanitized(), true));
            assert_eq!(a.sample(ms(10_000)), (to.sanitized(), true));
            let (mid, done) = a.sample(ms(150));
            assert!(!done && mid.zoom > 12.0 && mid.zoom < 15.5 && mid.is_finite());
        }
        let instant = CameraAnimation::ease(from, to, Duration::ZERO, Easing::Linear);
        assert_eq!(instant.sample(Duration::ZERO), (to.sanitized(), true));
    }

    #[test]
    fn ease_takes_short_ways() {
        let from = Camera::new(LngLat::new(170.0, 0.0), 3.0).with_bearing(170.0);
        let to = Camera::new(LngLat::new(-170.0, 0.0), 3.0).with_bearing(-170.0);
        let a = CameraAnimation::ease(from, to, ms(100), Easing::Linear);
        let (mid, _) = a.sample(ms(50));
        assert!((mid.center.lng.abs() - 180.0).abs() < 1e-9, "{mid:?}");
        assert!((mid.bearing.abs() - 180.0).abs() < 1e-9, "{mid:?}");
    }

    #[test]
    fn ease_zoom_is_linear_in_log_space() {
        let from = Camera::new(LngLat::default(), 2.0);
        let to = Camera::new(LngLat::default(), 6.0);
        let a = CameraAnimation::ease(from, to, ms(100), Easing::Linear);
        assert!((a.sample(ms(25)).0.zoom - 3.0).abs() < 1e-12);
        assert!((a.sample(ms(50)).0.zoom - 4.0).abs() < 1e-12);
    }

    #[test]
    fn ease_around_keeps_anchor() {
        let from = Camera::new(LngLat::new(2.35, 48.85), 14.0).with_bearing(20.0).with_pitch(30.0);
        let to = Camera { zoom: 15.0, bearing: 50.0, ..from };
        let anchor = DVec2::new(100.0, 700.0);
        let ground = Transform::new(from, VIEWPORT).screen_to_mercator(anchor).unwrap();
        let a = CameraAnimation::ease_around(from, to, anchor, &VIEWPORT, ms(300), Easing::EMPHASIZED_DECELERATE);
        for i in 0..=30 {
            let (camera, _) = a.sample(ms(i * 10));
            let s = Transform::new(camera, VIEWPORT).mercator_to_screen(ground);
            assert!((s - anchor).length() < 1e-6, "{i}: {s}");
        }
        let (end, done) = a.sample(ms(300));
        assert!(done && end.zoom == 15.0 && end.bearing == 50.0);
    }

    #[test]
    fn fly_ends_exactly_and_zooms_out_on_long_paths() {
        let from = Camera::new(LngLat::new(-122.68, 45.52), 12.0);
        let to = Camera::new(LngLat::new(2.35, 48.85), 13.0).with_bearing(90.0);
        let a = CameraAnimation::fly(from, to, &VIEWPORT, None, Easing::Linear);
        assert!(a.duration() >= FLY_MIN_DURATION && a.duration() <= FLY_MAX_DURATION);
        assert_eq!(a.sample(Duration::ZERO), (from.sanitized(), false));
        assert_eq!(a.sample(a.duration()), (to.sanitized(), true));
        let (mid, _) = a.sample(a.duration() / 2);
        assert!(mid.zoom < 6.0, "a transatlantic flight zooms well out: {}", mid.zoom);
        // Zoom falls then rises; the path is continuous.
        let mut last = from;
        let n = 200;
        for i in 1..=n {
            let (c, _) = a.sample(a.duration() * i / n);
            assert!(c.is_finite());
            let jump = (c.center.to_mercator().to_dvec2() - last.center.to_mercator().to_dvec2()).length();
            assert!(jump < 0.05, "discontinuity at {i}: {jump}");
            last = c;
        }
    }

    #[test]
    fn fly_internal_curve_hits_target() {
        let from = Camera::new(LngLat::new(0.0, 0.0), 5.0);
        let to = Camera::new(LngLat::new(40.0, 20.0), 8.0);
        let a = CameraAnimation::fly(from, to, &VIEWPORT, None, Easing::Linear);
        let Path::Fly(flight) = a.path else { panic!("expected a flight") };
        let (u, dz) = flight.at(flight.length);
        assert!((u - 1.0).abs() < 1e-9, "u(S) = {u}");
        assert!((dz - 3.0).abs() < 1e-9, "Δzoom(S) = {dz}");
        // Matches d3's formulation with the original (cancellation-prone) expressions.
        let rho: f64 = FLY_RHO;
        let (w0, w1) = (412.0 / world_size(5.0), 412.0 / world_size(8.0));
        let u1 = (to.center.to_mercator().to_dvec2() - from.center.to_mercator().to_dvec2()).length();
        let b = |w: f64, sign: f64| (w1 * w1 - w0 * w0 + sign * rho.powi(4) * u1 * u1) / (2.0 * w * rho * rho * u1);
        let r = |b: f64| ((b * b + 1.0).sqrt() - b).ln();
        let (r0, r1) = (r(b(w0, 1.0)), r(b(w1, -1.0)));
        assert!(((r1 - r0) / rho - flight.length).abs() < 1e-9);
        let s = 0.37 * flight.length;
        let u_d3 = w0 / (rho * rho * u1) * (r0.cosh() * (rho * s + r0).tanh() - r0.sinh());
        let w_d3 = w0 * r0.cosh() / (rho * s + r0).cosh();
        let (u, dz) = flight.at(s);
        assert!((u - u_d3).abs() < 1e-9);
        assert!((dz - (w0 / w_d3).log2()).abs() < 1e-9);
        let expected = duration_from_secs(flight.length / FLY_SPEED).clamp(FLY_MIN_DURATION, FLY_MAX_DURATION);
        assert_eq!(a.duration(), expected);
    }

    #[test]
    fn fly_zoom_only_and_degenerate() {
        let from = Camera::new(LngLat::new(10.0, 10.0), 4.0);
        let to = Camera::new(LngLat::new(10.0, 10.0), 12.0);
        let a = CameraAnimation::fly(from, to, &VIEWPORT, None, Easing::Linear);
        let Path::Fly(flight) = a.path else { panic!("expected a flight") };
        assert!(matches!(flight.shape, FlightShape::ZoomOnly { .. }));
        assert!((flight.length - (2f64.powi(8)).ln() / FLY_RHO).abs() < 1e-12);
        let mut last = 4.0;
        for i in 1..=50 {
            let z = a.sample(a.duration() * i / 50).0.zoom;
            assert!(z >= last - 1e-12);
            last = z;
        }
        assert_eq!(last, 12.0);
        // Same place and zoom: a plain (bearing-only) ease.
        let rotate = CameraAnimation::fly(from, from.with_bearing(45.0), &VIEWPORT, None, Easing::Linear);
        assert!(matches!(rotate.path, Path::Ease { .. }));
        assert_eq!(rotate.sample(rotate.duration()).0.bearing, 45.0);
    }

    #[test]
    fn fly_is_robust_at_extremes() {
        let from = Camera::new(LngLat::new(0.0, 0.0), 22.0);
        let to = Camera::new(LngLat::new(0.000_000_01, 0.0), 0.0);
        let a = CameraAnimation::fly(from, to, &VIEWPORT, None, Easing::Linear);
        for i in 0..=100 {
            assert!(a.sample(a.duration() * i / 100).0.is_finite());
        }
        let bad = Camera { center: LngLat::new(f64::NAN, f64::INFINITY), zoom: f64::NAN, ..Camera::default() };
        let a = CameraAnimation::fly(bad, to, &Viewport::new(f64::NAN, 0.0, 0.0), None, Easing::Linear);
        for i in 0..=10 {
            assert!(a.sample(a.duration() * i / 10).0.is_finite());
        }
    }
}
