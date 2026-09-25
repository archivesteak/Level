//! Release-velocity estimation: a least-squares quadratic over recent samples, as Android's `VelocityTracker`
//! (strategy LSQ2) does.

/// Samples older than this (relative to the newest) are ignored.
pub const VELOCITY_HORIZON_NS: u64 = 100_000_000;

/// At most this many recent samples are used.
pub const VELOCITY_MAX_SAMPLES: usize = 20;

/// A gap longer than this between samples means the pointer stopped: older samples are ignored, and a release this
/// long after the last sample has zero velocity.
pub const VELOCITY_STOP_GAP_NS: u64 = 40_000_000;

/// Estimates the rate of change of one scalar (a coordinate, `log₂` of a pinch span, an unwrapped angle) from
/// timestamped samples.
///
/// The estimate is the slope at the newest sample of the least-squares quadratic through the samples of the last
/// [`VELOCITY_HORIZON_NS`], at most [`VELOCITY_MAX_SAMPLES`] of them, stopping at the first gap longer than
/// [`VELOCITY_STOP_GAP_NS`]. With two usable samples the fit is linear; with one, the velocity is zero. The tracker
/// never allocates.
#[derive(Clone, Debug)]
pub struct VelocityTracker {
    times: [u64; VELOCITY_MAX_SAMPLES],
    values: [f64; VELOCITY_MAX_SAMPLES],
    /// Number of stored samples.
    len: usize,
    /// Index of the newest sample.
    head: usize,
}

impl Default for VelocityTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl VelocityTracker {
    /// An empty tracker.
    #[must_use]
    pub const fn new() -> Self {
        Self { times: [0; VELOCITY_MAX_SAMPLES], values: [0.0; VELOCITY_MAX_SAMPLES], len: 0, head: 0 }
    }

    /// Forgets every sample.
    pub fn clear(&mut self) {
        self.len = 0;
    }

    /// Number of stored samples.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether no samples are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Time of the newest sample.
    #[must_use]
    pub fn last_time(&self) -> Option<u64> {
        (self.len > 0).then(|| self.times[self.head])
    }

    /// Records `value` at `time_ns`. Non-finite values are ignored; a sample older than the newest is ignored; one
    /// with the same time replaces the newest.
    pub fn add(&mut self, time_ns: u64, value: f64) {
        if !value.is_finite() {
            return;
        }
        if let Some(last) = self.last_time() {
            if time_ns < last {
                return;
            }
            if time_ns == last {
                self.values[self.head] = value;
                return;
            }
        }
        self.head = if self.len == 0 { 0 } else { (self.head + 1) % VELOCITY_MAX_SAMPLES };
        self.times[self.head] = time_ns;
        self.values[self.head] = value;
        self.len = (self.len + 1).min(VELOCITY_MAX_SAMPLES);
    }

    /// The velocity (units per second) at the newest sample.
    #[must_use]
    pub fn velocity(&self) -> f64 {
        let Some(newest) = self.last_time() else { return 0.0 };
        // Gather the usable samples, newest first, as (seconds before newest, value relative to newest).
        let mut t = [0.0f64; VELOCITY_MAX_SAMPLES];
        let mut v = [0.0f64; VELOCITY_MAX_SAMPLES];
        let newest_value = self.values[self.head];
        let mut count = 0;
        let mut previous = newest;
        for i in 0..self.len {
            let index = (self.head + VELOCITY_MAX_SAMPLES - i) % VELOCITY_MAX_SAMPLES;
            let time = self.times[index];
            if newest - time > VELOCITY_HORIZON_NS || previous - time > VELOCITY_STOP_GAP_NS {
                break;
            }
            t[count] = -((newest - time) as f64) * 1e-9;
            v[count] = self.values[index] - newest_value;
            count += 1;
            previous = time;
        }
        let velocity = match count {
            0 | 1 => 0.0,
            2 => linear_slope(&t[..2], &v[..2]),
            _ => quadratic_slope(&t[..count], &v[..count]).unwrap_or_else(|| linear_slope(&t[..count], &v[..count])),
        };
        if velocity.is_finite() { velocity } else { 0.0 }
    }

    /// The velocity for a release at `release_ns`: zero if the newest sample is more than
    /// [`VELOCITY_STOP_GAP_NS`] older (the pointer had stopped), otherwise [`velocity`](Self::velocity).
    #[must_use]
    pub fn release_velocity(&self, release_ns: u64) -> f64 {
        match self.last_time() {
            Some(last) if release_ns.saturating_sub(last) <= VELOCITY_STOP_GAP_NS => self.velocity(),
            _ => 0.0,
        }
    }
}

/// Slope of the least-squares line.
fn linear_slope(t: &[f64], v: &[f64]) -> f64 {
    let n = t.len() as f64;
    let (st, sv) = (t.iter().sum::<f64>(), v.iter().sum::<f64>());
    let (mt, mv) = (st / n, sv / n);
    let (mut stt, mut stv) = (0.0, 0.0);
    for (&ti, &vi) in t.iter().zip(v) {
        stt += (ti - mt) * (ti - mt);
        stv += (ti - mt) * (vi - mv);
    }
    if stt > 0.0 { stv / stt } else { 0.0 }
}

/// Slope at `t = 0` of the least-squares quadratic `v = a·t² + b·t + c` (i.e. `b`), or `None` if the normal
/// equations are (nearly) singular.
fn quadratic_slope(t: &[f64], v: &[f64]) -> Option<f64> {
    let n = t.len() as f64;
    let (mut sx, mut sx2, mut sx3, mut sx4, mut sy, mut sxy, mut sx2y) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for (&x, &y) in t.iter().zip(v) {
        let x2 = x * x;
        sx += x;
        sx2 += x2;
        sx3 += x2 * x;
        sx4 += x2 * x2;
        sy += y;
        sxy += x * y;
        sx2y += x2 * y;
    }
    // Centred sums (as AOSP's solveUnweightedLeastSquaresDeg2).
    let sxx = sx2 - sx * sx / n;
    let sxy_c = sxy - sx * sy / n;
    let sxx2 = sx3 - sx * sx2 / n;
    let sx2y_c = sx2y - sx2 * sy / n;
    let sx2x2 = sx4 - sx2 * sx2 / n;
    let denominator = sxx * sx2x2 - sxx2 * sxx2;
    if denominator.is_nan() || denominator <= 1e-12 * sxx * sx2x2 {
        return None;
    }
    Some((sxy_c * sx2x2 - sx2y_c * sxx2) / denominator)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    #[test]
    fn empty_single_and_linear() {
        let mut v = VelocityTracker::new();
        assert_eq!(v.velocity(), 0.0);
        v.add(0, 5.0);
        assert_eq!(v.velocity(), 0.0);
        v.add(10 * MS, 15.0);
        assert!((v.velocity() - 1000.0).abs() < 1e-9);
    }

    #[test]
    fn constant_velocity_and_acceleration() {
        let mut v = VelocityTracker::new();
        for i in 0..30u64 {
            v.add(i * 8 * MS + 1_000_000_000, 3.0 + 250.0 * (i * 8) as f64 / 1000.0);
        }
        assert!((v.velocity() - 250.0).abs() < 1e-6, "{}", v.velocity());
        // A quadratic path is fitted exactly: x = 0.5·a·t², v(t_last) = a·t_last.
        let mut v = VelocityTracker::new();
        for i in 0..=12u64 {
            let t = (i * 8) as f64 / 1000.0;
            v.add(i * 8 * MS, 0.5 * 2000.0 * t * t);
        }
        assert!((v.velocity() - 2000.0 * 0.096).abs() < 1e-6, "{}", v.velocity());
    }

    #[test]
    fn noisy_samples() {
        // 1500 px/s with ±1.5 px deterministic jitter, sampled at 120 Hz with jittered timing.
        let mut v = VelocityTracker::new();
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut noise = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % 1000) as f64 / 1000.0 - 0.5
        };
        let mut t = 0u64;
        for _ in 0..40 {
            t += 8 * MS + (noise() * 2.0 * MS as f64) as u64;
            v.add(t, 1500.0 * t as f64 * 1e-9 + 3.0 * noise());
        }
        let estimate = v.velocity();
        assert!((estimate - 1500.0).abs() < 150.0, "{estimate}");
    }

    #[test]
    fn horizon_and_gap_rules() {
        let mut v = VelocityTracker::new();
        // Old fast motion, a 50 ms pause, then slow motion: only the slow motion counts.
        for i in 0..10u64 {
            v.add(i * 5 * MS, i as f64 * 50.0);
        }
        let resume = 45 * MS + 50 * MS;
        for i in 0..5u64 {
            v.add(resume + i * 10 * MS, 450.0 + i as f64);
        }
        assert!((v.velocity() - 100.0).abs() < 1e-6, "{}", v.velocity());
        // Release within 40 ms keeps the velocity; later, it is zero.
        let last = v.last_time().unwrap();
        assert!(v.release_velocity(last + 40 * MS) != 0.0);
        assert_eq!(v.release_velocity(last + 41 * MS), 0.0);
        // Samples beyond 100 ms are ignored.
        let mut v = VelocityTracker::new();
        v.add(0, 0.0);
        v.add(150 * MS, 1000.0);
        v.add(160 * MS, 1010.0);
        assert!((v.velocity() - 1000.0).abs() < 1e-6);
    }

    #[test]
    fn robust_inputs() {
        let mut v = VelocityTracker::new();
        v.add(10, 1.0);
        v.add(10, 2.0); // same time replaces
        v.add(5, 100.0); // older ignored
        v.add(20, f64::NAN); // ignored
        assert_eq!(v.len(), 1);
        v.add(11, 1e300);
        assert!(v.velocity().is_finite());
        for i in 0..100 {
            v.add(100 + i, 0.0);
        }
        assert_eq!(v.len(), VELOCITY_MAX_SAMPLES);
        assert_eq!(v.velocity(), 0.0);
        v.clear();
        assert!(v.is_empty() && v.last_time().is_none());
    }
}
