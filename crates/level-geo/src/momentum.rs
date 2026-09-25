//! Momentum after a fling, closed-form in absolute time: Android's `OverScroller` spline, `UIScrollView`-style
//! exponential decay, and zoom decay.

use std::time::Duration;

use glam::DVec2;

use crate::math::{duration_from_secs, finite_clamp, finite_or};

/// `OverScroller`'s inflexion point of the deceleration spline.
pub const ANDROID_INFLEXION: f64 = 0.35;

/// Android's default scroll friction (`ViewConfiguration.getScrollFriction()`).
pub const ANDROID_FRICTION: f64 = 0.015;

/// Standard gravity, m/s².
const GRAVITY_EARTH: f64 = 9.80665;

/// Inches per metre, as AOSP writes it.
const INCHES_PER_METER: f64 = 39.37;

/// `OverScroller`'s spline tensions and derived control points.
const START_TENSION: f64 = 0.5;
const END_TENSION: f64 = 1.0;
const P1: f64 = START_TENSION * ANDROID_INFLEXION;
const P2: f64 = 1.0 - END_TENSION * (1.0 - ANDROID_INFLEXION);
const SPLINE_SAMPLES: usize = 100;

/// Normalised position over normalised time, sampled like AOSP's `SPLINE_POSITION` (built the same way, in f64).
const SPLINE_POSITION: [f64; SPLINE_SAMPLES + 1] = spline_table();

// The curve runs from 0 to 1 and decelerates: half the time covers over three quarters of the distance.
const _: () = assert!(
    SPLINE_POSITION[0] == 0.0 && SPLINE_POSITION[SPLINE_SAMPLES] == 1.0 && SPLINE_POSITION[SPLINE_SAMPLES / 2] > 0.75
);

const fn spline_table() -> [f64; SPLINE_SAMPLES + 1] {
    let mut table = [0.0; SPLINE_SAMPLES + 1];
    let mut x_min = 0.0f64;
    let mut i = 0;
    while i < SPLINE_SAMPLES {
        let alpha = i as f64 / SPLINE_SAMPLES as f64;
        let mut x_max = 1.0f64;
        let mut x;
        let mut coef;
        loop {
            x = x_min + (x_max - x_min) / 2.0;
            coef = 3.0 * x * (1.0 - x);
            let tx = coef * ((1.0 - x) * P1 + x * P2) + x * x * x;
            if (tx - alpha).abs() < 1e-5 {
                break;
            }
            if tx > alpha {
                x_max = x;
            } else {
                x_min = x;
            }
        }
        table[i] = coef * ((1.0 - x) * START_TENSION + x) + x * x * x;
        i += 1;
    }
    // The bisection stops within 1e-5 of the target, leaving table[0] at about 2e-5; the curve starts at 0.
    table[0] = 0.0;
    table[SPLINE_SAMPLES] = 1.0;
    table
}

/// AOSP's `DECELERATION_RATE = ln(0.78) / ln(0.9)` ≈ 2.358.
fn deceleration_rate() -> f64 {
    0.78f64.ln() / 0.9f64.ln()
}

/// `UIScrollView.DecelerationRate.normal`: velocity is multiplied by this every millisecond.
pub const IOS_DECELERATION_RATE: f64 = 0.998;

/// iOS decay stops once the speed falls below this, in points per second.
pub const IOS_STOP_SPEED: f64 = 0.5;

/// Zoom momentum decays by this factor per millisecond (in `log₂` zoom space).
pub const ZOOM_DECELERATION_RATE: f64 = 0.99;

/// Zoom momentum starts at no more than this many zoom levels per second.
pub const MAX_ZOOM_FLING_VELOCITY: f64 = 3.0;

/// Zoom momentum stops once it is slower than this, in zoom levels per second.
pub const ZOOM_STOP_SPEED: f64 = 0.01;

/// Speeds are capped at this many logical px per second, far above any real fling, so the maths stays finite.
const MAX_SPEED: f64 = 1.0e6;

/// Android's fling: `OverScroller`'s spline, applied along the fling direction.
///
/// With `coeff = 9.80665 · 39.37 · (density·160) · 0.84` and `l = ln(0.35·|v| / (0.015·coeff))` (velocity in
/// physical px), the fling lasts `e^(l / (DECEL − 1))` s and travels `0.015·coeff·e^(DECEL/(DECEL − 1) · l)` px,
/// with `DECEL = ln 0.78 / ln 0.9`; position over time follows AOSP's 100-sample spline table. Distances here are
/// in logical px (dp): velocity is scaled by `density` in and distance out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AndroidFling {
    direction: DVec2,
    distance: f64,
    duration: f64,
}

impl AndroidFling {
    /// A fling at `velocity` (logical px/s) on a screen of `density` physical px per dp (`DisplayMetrics.density`;
    /// clamped to 0.1..=16, 1 if not finite). A zero or non-finite velocity gives a fling that does not move.
    #[must_use]
    pub fn new(velocity: DVec2, density: f64) -> Self {
        let speed = velocity.length();
        if !speed.is_finite() || speed <= 0.0 {
            return Self { direction: DVec2::ZERO, distance: 0.0, duration: 0.0 };
        }
        let direction = velocity / speed;
        let speed = speed.min(MAX_SPEED);
        let density = finite_clamp(density, 0.1, 16.0, 1.0);
        let coefficient = GRAVITY_EARTH * INCHES_PER_METER * (density * 160.0) * 0.84;
        let l = (ANDROID_INFLEXION * speed * density / (ANDROID_FRICTION * coefficient)).ln();
        let decel = deceleration_rate();
        let duration = (l / (decel - 1.0)).exp();
        let distance = ANDROID_FRICTION * coefficient * (decel / (decel - 1.0) * l).exp() / density;
        Self { direction, distance, duration }
    }

    /// How long the fling moves.
    #[must_use]
    pub fn duration(&self) -> Duration {
        duration_from_secs(self.duration)
    }

    /// Total distance travelled, in logical px.
    #[must_use]
    pub fn distance(&self) -> f64 {
        self.distance
    }

    /// Displacement from the start, `elapsed` after it (constant once finished).
    #[must_use]
    pub fn offset_at(&self, elapsed: Duration) -> DVec2 {
        self.direction * self.distance * spline(self.progress(elapsed)).0
    }

    /// Velocity (logical px/s) `elapsed` after the start.
    #[must_use]
    pub fn velocity_at(&self, elapsed: Duration) -> DVec2 {
        if self.duration <= 0.0 {
            return DVec2::ZERO;
        }
        self.direction * spline(self.progress(elapsed)).1 * self.distance / self.duration
    }

    fn progress(&self, elapsed: Duration) -> f64 {
        if self.duration <= 0.0 || elapsed >= self.duration() { 1.0 } else { elapsed.as_secs_f64() / self.duration }
    }
}

/// Spline position and its slope at normalised time `t`, interpolated linearly as `OverScroller` does.
fn spline(t: f64) -> (f64, f64) {
    if t.is_nan() || t >= 1.0 {
        return (1.0, 0.0);
    }
    let t = t.max(0.0);
    let scaled = t * SPLINE_SAMPLES as f64;
    let index = (scaled as usize).min(SPLINE_SAMPLES - 1);
    let (d_inf, d_sup) = (SPLINE_POSITION[index], SPLINE_POSITION[index + 1]);
    let slope = (d_sup - d_inf) * SPLINE_SAMPLES as f64;
    (d_inf + (t - index as f64 / SPLINE_SAMPLES as f64) * slope, slope)
}

/// Exponential decay of a scalar velocity, closed-form: velocity is multiplied by `rate` every millisecond.
///
/// With `k = 1000·ln(rate)` (per second), the offset is `x(t) = v₀·(rate^(1000t) − 1)/k`, tending to the rest
/// offset `−v₀/k`. The motion stops once the speed falls below `stop_speed`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Decay {
    velocity: f64,
    k: f64,
    duration: f64,
}

impl Decay {
    /// A decay from `velocity` (units/s). `rate_per_ms` is clamped to 0.5..=0.99999 (0.998 if not finite);
    /// `stop_speed` must be positive (0.5 otherwise). Non-finite velocity counts as 0.
    #[must_use]
    pub fn new(velocity: f64, rate_per_ms: f64, stop_speed: f64) -> Self {
        let rate = finite_clamp(rate_per_ms, 0.5, 0.999_99, IOS_DECELERATION_RATE);
        let stop = if stop_speed.is_finite() && stop_speed > 0.0 { stop_speed } else { IOS_STOP_SPEED };
        let velocity = finite_or(velocity, 0.0).clamp(-MAX_SPEED, MAX_SPEED);
        let k = 1000.0 * rate.ln();
        let duration = if velocity.abs() > stop { (stop / velocity.abs()).ln() / k } else { 0.0 };
        Self { velocity, k, duration }
    }

    /// `UIScrollView`'s normal deceleration (0.998 per ms, stopping below 0.5 pt/s).
    #[must_use]
    pub fn ios(velocity: f64) -> Self {
        Self::new(velocity, IOS_DECELERATION_RATE, IOS_STOP_SPEED)
    }

    /// Zoom momentum in `log₂` space: velocity (levels/s) capped at ±[`MAX_ZOOM_FLING_VELOCITY`], 0.99 per ms.
    #[must_use]
    pub fn zoom(velocity: f64) -> Self {
        let velocity = finite_or(velocity, 0.0).clamp(-MAX_ZOOM_FLING_VELOCITY, MAX_ZOOM_FLING_VELOCITY);
        Self::new(velocity, ZOOM_DECELERATION_RATE, ZOOM_STOP_SPEED)
    }

    /// The (sanitised) initial velocity.
    #[must_use]
    pub fn initial_velocity(&self) -> f64 {
        self.velocity
    }

    /// How long the motion lasts.
    #[must_use]
    pub fn duration(&self) -> Duration {
        duration_from_secs(self.duration)
    }

    /// Offset from the start `elapsed` after it (constant once finished).
    #[must_use]
    pub fn offset_at(&self, elapsed: Duration) -> f64 {
        let t = elapsed.as_secs_f64().min(self.duration);
        self.velocity * (self.k * t).exp_m1() / self.k
    }

    /// Velocity `elapsed` after the start (0 once finished).
    #[must_use]
    pub fn velocity_at(&self, elapsed: Duration) -> f64 {
        let t = elapsed.as_secs_f64();
        if t >= self.duration { 0.0 } else { self.velocity * (self.k * t).exp() }
    }

    /// Where an unstopped decay would come to rest: `−v₀/k`.
    #[must_use]
    pub fn rest_offset(&self) -> f64 {
        -self.velocity / self.k
    }

    /// Where this decay actually stops (just short of the rest offset).
    #[must_use]
    pub fn final_offset(&self) -> f64 {
        self.offset_at(Duration::MAX)
    }
}

/// How a pan continues after the finger lifts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FlingModel {
    /// Android's `OverScroller` spline, scaled by the viewport's pixel ratio (screen density).
    AndroidSpline,
    /// `UIScrollView`-style exponential decay with the given rate per millisecond (0.998 normal, 0.99 fast).
    IosDecay {
        /// Velocity multiplier per millisecond.
        deceleration_rate: f64,
    },
}

impl FlingModel {
    /// iOS decay at the normal rate.
    pub const IOS: Self = Self::IosDecay { deceleration_rate: IOS_DECELERATION_RATE };
}

/// A running pan fling, in either model: a straight-line displacement over time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fling {
    /// Android spline.
    Android(AndroidFling),
    /// Exponential decay along `direction` (a unit vector) of the speed.
    Decay {
        /// Unit direction of travel.
        direction: DVec2,
        /// Decay of the speed.
        decay: Decay,
    },
}

impl Fling {
    /// A fling at `velocity` (logical px/s). `density` (physical px per logical px) only matters to the Android
    /// model.
    #[must_use]
    pub fn new(model: FlingModel, velocity: DVec2, density: f64) -> Self {
        match model {
            FlingModel::AndroidSpline => Self::Android(AndroidFling::new(velocity, density)),
            FlingModel::IosDecay { deceleration_rate } => {
                let speed = velocity.length();
                let (direction, speed) = if speed.is_finite() && speed > 0.0 {
                    (velocity / speed, speed.min(MAX_SPEED))
                } else {
                    (DVec2::ZERO, 0.0)
                };
                Self::Decay { direction, decay: Decay::new(speed, deceleration_rate, IOS_STOP_SPEED) }
            }
        }
    }

    /// Displacement from the start, `elapsed` after it.
    #[must_use]
    pub fn offset_at(&self, elapsed: Duration) -> DVec2 {
        match self {
            Self::Android(f) => f.offset_at(elapsed),
            Self::Decay { direction, decay } => *direction * decay.offset_at(elapsed),
        }
    }

    /// How long the fling moves.
    #[must_use]
    pub fn duration(&self) -> Duration {
        match self {
            Self::Android(f) => f.duration(),
            Self::Decay { decay, .. } => decay.duration(),
        }
    }

    /// The total displacement, known in advance (for prefetching where the fling ends).
    #[must_use]
    pub fn final_offset(&self) -> DVec2 {
        self.offset_at(Duration::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn within(actual: f64, expected: f64, fraction: f64) -> bool {
        (actual - expected).abs() <= expected.abs() * fraction
    }

    #[test]
    fn android_spline_matches_reference_numbers() {
        let f = AndroidFling::new(DVec2::new(1500.0, 0.0), 2.625);
        let ms = f.duration().as_secs_f64() * 1000.0;
        assert!(within(ms, 748.0, 0.01), "{ms} ms");
        assert!(within(f.distance(), 393.0, 0.01), "{} dp", f.distance());
        let f = AndroidFling::new(DVec2::new(0.0, -3000.0), 2.625);
        let ms = f.duration().as_secs_f64() * 1000.0;
        assert!(within(ms, 1247.0, 0.01), "{ms} ms");
        assert!(within(f.distance(), 1309.0, 0.01), "{} dp", f.distance());
        assert!((f.offset_at(f.duration()) - DVec2::new(0.0, -f.distance())).length() < 1e-9);
        assert!(f.velocity_at(f.duration()).length() < 1e-9);
    }

    #[test]
    fn spline_table_shape() {
        assert!(SPLINE_POSITION.windows(2).all(|w| w[1] > w[0]));
        let f = AndroidFling::new(DVec2::new(2000.0, 1000.0), 3.0);
        let mut last = 0.0;
        for i in 0..=100u32 {
            let d = f.offset_at(f.duration() * i / 100).length();
            assert!(d >= last);
            last = d;
        }
        let dir = f.offset_at(f.duration() / 3).normalize();
        assert!((dir - DVec2::new(2.0, 1.0).normalize()).length() < 1e-12, "straight line");
    }

    #[test]
    fn android_degenerate() {
        let f = AndroidFling::new(DVec2::ZERO, 2.0);
        assert_eq!(f.duration(), Duration::ZERO);
        assert_eq!(f.offset_at(Duration::from_secs(1)), DVec2::ZERO);
        let f = AndroidFling::new(DVec2::new(f64::NAN, 1.0), f64::NAN);
        assert_eq!(f.offset_at(Duration::from_secs(1)), DVec2::ZERO);
        let f = AndroidFling::new(DVec2::new(1e300, 0.0), 0.0);
        assert!(f.offset_at(Duration::from_millis(5)).is_finite());
    }

    #[test]
    fn ios_decay_rest_point() {
        let d = Decay::ios(1000.0);
        let k = 1000.0 * IOS_DECELERATION_RATE.ln();
        assert!((d.rest_offset() - (-1000.0 / k)).abs() < 1e-9);
        assert!((d.rest_offset() - 499.5).abs() < 0.1, "{}", d.rest_offset());
        // x(t) = v₀(d^(1000t) − 1)/k.
        let t = 0.25;
        let expected = 1000.0 * (IOS_DECELERATION_RATE.powf(1000.0 * t) - 1.0) / k;
        assert!((d.offset_at(Duration::from_secs_f64(t)) - expected).abs() < 1e-9);
        // Stops at 0.5 pt/s, 0.25 pt short of rest.
        assert!((d.velocity_at(d.duration() - Duration::from_nanos(1)) - IOS_STOP_SPEED).abs() < 1e-3);
        assert!((d.rest_offset() - d.final_offset() - IOS_STOP_SPEED / -k).abs() < 1e-6);
        assert_eq!(Decay::ios(0.4).duration(), Duration::ZERO);
        assert_eq!(Decay::ios(-1000.0).rest_offset(), -d.rest_offset());
    }

    #[test]
    fn zoom_decay_is_capped() {
        let z = Decay::zoom(10.0);
        assert_eq!(z.initial_velocity(), MAX_ZOOM_FLING_VELOCITY);
        let k = 1000.0 * ZOOM_DECELERATION_RATE.ln();
        assert!((z.rest_offset() + 3.0 / k).abs() < 1e-12);
        assert!(z.rest_offset() < 0.31);
        assert_eq!(Decay::zoom(f64::NAN).final_offset(), 0.0);
        assert_eq!(Decay::zoom(-50.0).initial_velocity(), -MAX_ZOOM_FLING_VELOCITY);
    }

    #[test]
    fn fling_models() {
        let a = Fling::new(FlingModel::AndroidSpline, DVec2::new(1500.0, 0.0), 2.625);
        assert!(within(a.final_offset().x, 393.0, 0.01));
        let i = Fling::new(FlingModel::IOS, DVec2::new(0.0, 1000.0), 3.0);
        assert!((i.final_offset().y - 499.25).abs() < 0.1, "{}", i.final_offset());
        assert!(i.duration() > Duration::from_secs(3));
        let none = Fling::new(FlingModel::IOS, DVec2::new(f64::INFINITY, 0.0), 1.0);
        assert_eq!(none.final_offset(), DVec2::ZERO);
    }
}
