//! Easing curves: linear, cubic Bézier and springs.

use std::f64::consts::TAU;
use std::time::Duration;

use crate::math::duration_from_secs;

/// A timing curve mapping normalised time `t ∈ [0, 1]` to progress. Progress is exactly 0 at `t = 0` and exactly 1
/// at `t = 1`; in between it may overshoot (an under-damped spring, a Bézier with `y` outside 0..1).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Easing {
    /// Progress equals time.
    #[default]
    Linear,
    /// A CSS-style cubic Bézier.
    CubicBezier(CubicBezier),
    /// A spring from rest, stretched so it settles at `t = 1` (see [`Easing::natural_duration`]).
    Spring(Spring),
}

impl Easing {
    /// Material 3 "emphasized decelerate": Android's default for camera animations.
    pub const EMPHASIZED_DECELERATE: Self = Self::CubicBezier(CubicBezier::EMPHASIZED_DECELERATE);

    /// Material 3 "standard".
    pub const STANDARD: Self = Self::CubicBezier(CubicBezier::STANDARD);

    /// A critically damped spring ([`Spring::DEFAULT`]): iOS's default for camera animations.
    pub const SPRING: Self = Self::Spring(Spring::DEFAULT);

    /// Progress at normalised time `t` (clamped to `0..=1`; NaN counts as 0).
    #[must_use]
    pub fn ease(&self, t: f64) -> f64 {
        if t.is_nan() || t <= 0.0 {
            return 0.0;
        }
        if t >= 1.0 {
            return 1.0;
        }
        match self {
            Self::Linear => t,
            Self::CubicBezier(curve) => curve.solve(t),
            Self::Spring(spring) => spring.value_at(t * spring.settling_seconds()),
        }
    }

    /// The duration the curve implies on its own: a spring's settling time; `None` for curves that take any
    /// duration.
    #[must_use]
    pub fn natural_duration(&self) -> Option<Duration> {
        match self {
            Self::Spring(spring) => Some(spring.settling_duration()),
            Self::Linear | Self::CubicBezier(_) => None,
        }
    }
}

/// A cubic Bézier timing curve from (0, 0) to (1, 1) with control points (x1, y1) and (x2, y2), as in CSS
/// `cubic-bezier()`.
///
/// `x` of each control point is clamped to 0..1 so the curve is a function of time; `y` may be anything finite.
/// [`solve`](Self::solve) inverts `x(t)` with Newton's method and falls back to bisection, so it converges for every
/// valid curve, including ones with vertical tangents.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CubicBezier {
    points: [f64; 4],
    ax: f64,
    bx: f64,
    cx: f64,
    ay: f64,
    by: f64,
    cy: f64,
}

impl CubicBezier {
    /// Material 3 "emphasized decelerate": (0.05, 0.7, 0.1, 1.0).
    pub const EMPHASIZED_DECELERATE: Self = Self::new(0.05, 0.7, 0.1, 1.0);

    /// Material 3 "standard": (0.2, 0.0, 0.0, 1.0).
    pub const STANDARD: Self = Self::new(0.2, 0.0, 0.0, 1.0);

    /// CSS `ease`: (0.25, 0.1, 0.25, 1.0).
    pub const EASE: Self = Self::new(0.25, 0.1, 0.25, 1.0);

    /// Creates a curve. Non-finite control values fall back to the linear curve's (x1 = y1 = 0, x2 = y2 = 1), and
    /// `x1`, `x2` are clamped to `0..=1`.
    #[must_use]
    pub const fn new(x1: f64, y1: f64, x2: f64, y2: f64) -> Self {
        const fn clean(v: f64, fallback: f64, clamp: bool) -> f64 {
            if !v.is_finite() {
                fallback
            } else if clamp {
                v.clamp(0.0, 1.0)
            } else {
                v
            }
        }
        let x1 = clean(x1, 0.0, true);
        let y1 = clean(y1, 0.0, false);
        let x2 = clean(x2, 1.0, true);
        let y2 = clean(y2, 1.0, false);
        let cx = 3.0 * x1;
        let bx = 3.0 * (x2 - x1) - cx;
        let cy = 3.0 * y1;
        let by = 3.0 * (y2 - y1) - cy;
        Self { points: [x1, y1, x2, y2], ax: 1.0 - cx - bx, bx, cx, ay: 1.0 - cy - by, by, cy }
    }

    /// The (sanitised) control points `[x1, y1, x2, y2]`.
    #[must_use]
    pub const fn control_points(&self) -> [f64; 4] {
        self.points
    }

    /// The curve's `y` at `x` (clamped to `0..=1`, NaN counts as 0). Exact at both ends; accurate to about 1e-12
    /// in `x` elsewhere.
    #[must_use]
    pub fn solve(&self, x: f64) -> f64 {
        if x.is_nan() || x <= 0.0 {
            return 0.0;
        }
        if x >= 1.0 {
            return 1.0;
        }
        self.y(self.solve_t(x))
    }

    fn x(&self, t: f64) -> f64 {
        ((self.ax * t + self.bx) * t + self.cx) * t
    }

    fn y(&self, t: f64) -> f64 {
        ((self.ay * t + self.by) * t + self.cy) * t
    }

    fn dx(&self, t: f64) -> f64 {
        (3.0 * self.ax * t + 2.0 * self.bx) * t + self.cx
    }

    /// The parameter `t` with `x(t) = x`, for `x` in (0, 1). `x(t)` is monotonic because both control `x` values
    /// are in 0..1.
    fn solve_t(&self, x: f64) -> f64 {
        const TOLERANCE: f64 = 1e-12;
        let mut t = x;
        for _ in 0..8 {
            let error = self.x(t) - x;
            if error.abs() < TOLERANCE {
                return t;
            }
            let slope = self.dx(t);
            if slope.abs() < 1e-9 {
                break;
            }
            let next = t - error / slope;
            if !(0.0..=1.0).contains(&next) {
                break;
            }
            t = next;
        }
        let (mut lo, mut hi) = (0.0f64, 1.0f64);
        while hi - lo > 1e-15 {
            let mid = 0.5 * (lo + hi);
            let error = self.x(mid) - x;
            if error.abs() < TOLERANCE {
                return mid;
            }
            if error < 0.0 {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        0.5 * (lo + hi)
    }
}

/// A damped spring released from rest at 0 towards 1, parameterised like SwiftUI's `spring(response:dampingFraction:)`.
///
/// Fields are sanitised on use: `response_s` to 0.01..=10 s (0.5 if not finite), `damping_ratio` to 0.05..=20
/// (1 if not finite).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    /// The period of the undamped oscillation, in seconds: smaller is stiffer and faster.
    pub response_s: f64,
    /// 1 is critically damped (fastest without overshoot); below 1 bounces, above 1 creeps.
    pub damping_ratio: f64,
}

impl Default for Spring {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl Spring {
    /// Critically damped with a 0.5 s response (SwiftUI's `.smooth`).
    pub const DEFAULT: Self = Self::critically_damped(0.5);

    /// The spring counts as settled once it stays within this fraction of the distance from its target.
    pub const SETTLE_EPSILON: f64 = 1e-3;

    /// A critically damped spring with the given response in seconds.
    #[must_use]
    pub const fn critically_damped(response_s: f64) -> Self {
        Self { response_s, damping_ratio: 1.0 }
    }

    fn parameters(&self) -> (f64, f64) {
        let response = if self.response_s.is_finite() { self.response_s.clamp(0.01, 10.0) } else { 0.5 };
        let zeta = if self.damping_ratio.is_finite() { self.damping_ratio.clamp(0.05, 20.0) } else { 1.0 };
        (TAU / response, zeta)
    }

    /// Position at `t` seconds after release (0 at rest, tending to 1).
    #[must_use]
    pub fn value_at(&self, t: f64) -> f64 {
        if t.is_nan() || t <= 0.0 {
            return 0.0;
        }
        let (omega, zeta) = self.parameters();
        if (zeta - 1.0).abs() < 1e-6 {
            1.0 - (1.0 + omega * t) * (-omega * t).exp()
        } else if zeta < 1.0 {
            let omega_d = omega * (1.0 - zeta * zeta).sqrt();
            let decay = (-zeta * omega * t).exp();
            1.0 - decay * ((omega_d * t).cos() + zeta * omega / omega_d * (omega_d * t).sin())
        } else {
            let root = (zeta * zeta - 1.0).sqrt();
            let (r1, r2) = (-omega * (zeta - root), -omega * (zeta + root));
            1.0 + (r2 * (r1 * t).exp() - r1 * (r2 * t).exp()) / (r1 - r2)
        }
    }

    /// Time until the spring stays within [`SETTLE_EPSILON`](Self::SETTLE_EPSILON) of its target.
    #[must_use]
    pub fn settling_duration(&self) -> Duration {
        duration_from_secs(self.settling_seconds())
    }

    fn settling_seconds(&self) -> f64 {
        let (omega, zeta) = self.parameters();
        let eps = Self::SETTLE_EPSILON;
        if zeta < 1.0 - 1e-6 {
            // The oscillation's envelope is e^(−ζωt) / √(1 − ζ²).
            return (1.0 / (eps * (1.0 - zeta * zeta).sqrt())).ln() / (zeta * omega);
        }
        // Critically and over-damped springs approach monotonically: bisect on the distance left.
        let mut hi = 1.0 / omega;
        while 1.0 - self.value_at(hi) > eps && hi < 1.0e4 {
            hi *= 2.0;
        }
        let mut lo = 0.0;
        for _ in 0..60 {
            let mid = 0.5 * (lo + hi);
            if 1.0 - self.value_at(mid) > eps {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        hi
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Samples the curve parametrically and checks the solver recovers `y` for each `x`.
    fn check_curve(curve: CubicBezier) {
        let mut worst = 0.0f64;
        for i in 1..2000 {
            let t = f64::from(i) / 2000.0;
            let (x, y) = (curve.x(t), curve.y(t));
            if x <= 0.0 || x >= 1.0 {
                continue;
            }
            // The solver's job is to invert x(t); check that directly.
            let t_solved = curve.solve_t(x);
            assert!((curve.x(t_solved) - x).abs() < 1e-11, "{curve:?} x={x}");
            // Where x(t) is not flat, y(x) is well-conditioned, so y must match too.
            if curve.dx(t) > 1e-3 {
                worst = worst.max((curve.solve(x) - y).abs());
            }
        }
        assert!(worst < 1e-8, "{curve:?}: {worst}");
    }

    #[test]
    fn bezier_solver_accuracy() {
        for curve in [
            CubicBezier::EMPHASIZED_DECELERATE,
            CubicBezier::STANDARD,
            CubicBezier::EASE,
            CubicBezier::new(0.0, 0.0, 1.0, 1.0),
            CubicBezier::new(1.0, 0.0, 0.0, 1.0),
            CubicBezier::new(0.0, 1.0, 0.0, 1.0),
            CubicBezier::new(1.0, 0.0, 1.0, 0.0),
            CubicBezier::new(0.3, -0.6, 0.7, 1.6),
            CubicBezier::new(0.99, 0.0, 0.01, 1.0),
        ] {
            check_curve(curve);
        }
        // Linear control points give the identity.
        let linear = CubicBezier::new(0.0, 0.0, 1.0, 1.0);
        for i in 0..=100 {
            let x = f64::from(i) / 100.0;
            assert!((linear.solve(x) - x).abs() < 1e-12);
        }
    }

    #[test]
    fn bezier_known_values_and_ends() {
        // CSS `ease` at 0.5 is about 0.8024.
        assert!((CubicBezier::EASE.solve(0.5) - 0.802_403_4).abs() < 1e-6);
        for curve in [CubicBezier::EMPHASIZED_DECELERATE, CubicBezier::STANDARD] {
            assert_eq!(curve.solve(0.0), 0.0);
            assert_eq!(curve.solve(1.0), 1.0);
            assert_eq!(curve.solve(f64::NAN), 0.0);
            // Both presets are decelerating: ahead of linear in the middle, and monotonic.
            assert!(curve.solve(0.5) > 0.5);
            let mut last = 0.0;
            for i in 0..=1000 {
                let y = curve.solve(f64::from(i) / 1000.0);
                assert!(y >= last - 1e-12);
                last = y;
            }
        }
        let clamped = CubicBezier::new(-1.0, f64::NAN, 2.0, 1.0);
        assert_eq!(clamped.control_points(), [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn spring_settles() {
        for spring in [
            Spring::DEFAULT,
            Spring::critically_damped(0.2),
            Spring { response_s: 0.4, damping_ratio: 0.6 },
            Spring { response_s: 0.3, damping_ratio: 3.0 },
        ] {
            let settle = spring.settling_duration().as_secs_f64();
            assert!(settle > 0.0 && settle < 10.0, "{spring:?}: {settle}");
            for i in 0..200 {
                let t = settle + f64::from(i) * 0.01;
                assert!((1.0 - spring.value_at(t)).abs() <= Spring::SETTLE_EPSILON * 1.0001, "{spring:?} at {t}");
            }
            let easing = Easing::Spring(spring);
            assert_eq!(easing.ease(0.0), 0.0);
            assert_eq!(easing.ease(1.0), 1.0);
            assert_eq!(easing.natural_duration(), Some(spring.settling_duration()));
        }
        // 0.5 s critically damped: (1 + ωt)·e^(−ωt) = 1e-3 at ωt ≈ 9.233, t ≈ 0.735 s.
        assert!((Spring::DEFAULT.settling_duration().as_secs_f64() - 9.233 / (TAU / 0.5)).abs() < 1e-3);
    }

    #[test]
    fn spring_shapes() {
        let critical = Spring::DEFAULT;
        let mut last = 0.0;
        for i in 1..=300 {
            let v = critical.value_at(f64::from(i) * 0.005);
            assert!(v >= last && v <= 1.0, "critically damped springs never overshoot");
            last = v;
        }
        let bouncy = Spring { response_s: 0.5, damping_ratio: 0.3 };
        let peak = (1..300).map(|i| bouncy.value_at(f64::from(i) * 0.005)).fold(0.0, f64::max);
        assert!(peak > 1.2, "under-damped springs overshoot: {peak}");
        let silly = Spring { response_s: f64::NAN, damping_ratio: -3.0 };
        assert!(silly.value_at(0.3).is_finite() && silly.settling_duration() > Duration::ZERO);
    }

    #[test]
    fn linear_and_clamping() {
        assert_eq!(Easing::Linear.ease(0.25), 0.25);
        assert_eq!(Easing::Linear.ease(-1.0), 0.0);
        assert_eq!(Easing::Linear.ease(7.0), 1.0);
        assert_eq!(Easing::Linear.natural_duration(), None);
        assert_eq!(Easing::default(), Easing::Linear);
    }
}
