//! Interpolation curves.

/// How `interpolate` blends between two stops.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Curve {
    /// `linear`: proportional.
    Linear,
    /// `exp(base)`: exponential. Bases above 1 grow faster towards the upper stop.
    Exponential(f64),
    /// `bezier(x1, y1, x2, y2)`: a cubic Bézier through (0, 0) and (1, 1), like CSS `cubic-bezier`.
    Bezier(f64, f64, f64, f64),
}

impl Curve {
    /// The blend factor (0–1) at `x` between the stops `lower` and `upper`.
    pub fn factor(self, x: f64, lower: f64, upper: f64) -> f64 {
        let range = upper - lower;
        // Also catches NaN.
        if range.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
            return 0.0;
        }
        let progress = (x - lower).clamp(0.0, range);
        let t = match self {
            Curve::Linear => progress / range,
            Curve::Exponential(base) => exponential(base, progress, range),
            Curve::Bezier(x1, y1, x2, y2) => bezier(x1, y1, x2, y2, progress / range),
        };
        if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 }
    }
}

/// `(base^progress − 1) / (base^range − 1)`, computed without overflow for large ranges.
fn exponential(base: f64, progress: f64, range: f64) -> f64 {
    let ln_base = base.ln();
    if !ln_base.is_finite() || ln_base.abs() < 1e-12 {
        return progress / range;
    }
    if ln_base > 0.0 {
        // Divide numerator and denominator by base^range: stays within f64 for any range.
        ((progress - range) * ln_base).exp() * (-(-progress * ln_base).exp_m1()) / (-(-range * ln_base).exp_m1())
    } else {
        (progress * ln_base).exp_m1() / (range * ln_base).exp_m1()
    }
}

/// Evaluates the unit cubic Bézier with control points (x1, y1), (x2, y2) at `x` in 0–1.
fn bezier(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    // Polynomial coefficients of the curve's x(u) and y(u).
    let cx = 3.0 * x1;
    let bx = 3.0 * (x2 - x1) - cx;
    let ax = 1.0 - cx - bx;
    let cy = 3.0 * y1;
    let by = 3.0 * (y2 - y1) - cy;
    let ay = 1.0 - cy - by;
    let sample_x = |u: f64| ((ax * u + bx) * u + cx) * u;
    let sample_y = |u: f64| ((ay * u + by) * u + cy) * u;
    let slope_x = |u: f64| (3.0 * ax * u + 2.0 * bx) * u + cx;

    // Newton's method converges in a few steps for well-behaved curves…
    let mut u = x;
    for _ in 0..8 {
        let error = sample_x(u) - x;
        if error.abs() < 1e-9 {
            return sample_y(u);
        }
        let slope = slope_x(u);
        if slope.abs() < 1e-9 {
            break;
        }
        u -= error / slope;
    }
    // …and bisection is the fallback, since x(u) is monotonic for x1, x2 in 0–1.
    let (mut lo, mut hi) = (0.0, 1.0);
    u = x;
    for _ in 0..64 {
        let value = sample_x(u);
        if (value - x).abs() < 1e-9 {
            break;
        }
        if value < x {
            lo = u;
        } else {
            hi = u;
        }
        u = (lo + hi) / 2.0;
    }
    sample_y(u)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn linear_and_exponential() {
        assert!(close(Curve::Linear.factor(14.0, 10.0, 18.0), 0.5));
        assert!(close(Curve::Linear.factor(5.0, 10.0, 18.0), 0.0));
        assert!(close(Curve::Linear.factor(25.0, 10.0, 18.0), 1.0));
        // (2^2 − 1) / (2^4 − 1) = 3 / 15
        assert!(close(Curve::Exponential(2.0).factor(14.0, 12.0, 16.0), 0.2));
        // (1.5^1 − 1) / (1.5^4 − 1) = 0.5 / 4.0625
        assert!(close(Curve::Exponential(1.5).factor(13.0, 12.0, 16.0), 0.5 / 4.0625));
        // Base below 1: (0.5^1 − 1) / (0.5^2 − 1) = 0.5 / 0.75
        assert!(close(Curve::Exponential(0.5).factor(1.0, 0.0, 2.0), 0.5 / 0.75));
        assert!(close(Curve::Exponential(1.0).factor(1.0, 0.0, 4.0), 0.25));
        // Huge ranges don't overflow.
        let t = Curve::Exponential(2.0).factor(1e6 - 1.0, 0.0, 1e6);
        assert!(close(t, 0.5));
        assert!(close(Curve::Exponential(2.0).factor(0.0, 0.0, 1e6), 0.0));
        // Degenerate stops.
        assert_eq!(Curve::Linear.factor(1.0, 2.0, 2.0), 0.0);
    }

    #[test]
    fn bezier_known_values() {
        // CSS `ease-in-out` is symmetric.
        assert!(close(Curve::Bezier(0.42, 0.0, 0.58, 1.0).factor(0.5, 0.0, 1.0), 0.5));
        // CSS `ease` at 50%: a well-known reference value.
        let ease = Curve::Bezier(0.25, 0.1, 0.25, 1.0).factor(0.5, 0.0, 1.0);
        assert!((ease - 0.802_403_387_7).abs() < 1e-6, "{ease}");
        // The identity curve.
        assert!(close(Curve::Bezier(0.0, 0.0, 1.0, 1.0).factor(0.3, 0.0, 1.0), 0.3));
        // Endpoints.
        assert!(close(Curve::Bezier(0.9, 0.1, 0.1, 0.9).factor(0.0, 0.0, 1.0), 0.0));
        assert!(close(Curve::Bezier(0.9, 0.1, 0.1, 0.9).factor(1.0, 0.0, 1.0), 1.0));
        // Flat tangents (slope 0 at the ends) still converge through bisection.
        let t = Curve::Bezier(1.0, 0.0, 0.0, 1.0).factor(0.25, 0.0, 1.0);
        assert!(t > 0.0 && t < 0.25, "{t}");
    }
}
