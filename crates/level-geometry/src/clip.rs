//! Clipping to the range of `i16` vertex coordinates.
//!
//! Output vertices are `i16`, so input coordinates beyond that range have to be clipped, never clamped: clamping
//! each point would bend every edge that leaves the range, and the bend would reach back into the visible tile.
//! Clipping keeps each edge on its original line; only the new points on the border of the range are rounded to
//! whole units. Tile data never gets near the border (MVT tiles stay within about ±4200), so this is a cold path
//! that exists for robustness.

/// Smallest representable coordinate.
pub(crate) const MIN: i32 = i16::MIN as i32;
/// Largest representable coordinate.
pub(crate) const MAX: i32 = i16::MAX as i32;

/// Whether `v` is a representable coordinate.
#[inline]
pub(crate) fn fits(v: i32) -> bool {
    (MIN..=MAX).contains(&v)
}

/// Whether both coordinates of `p` are representable.
#[inline]
pub(crate) fn point_fits(p: [i32; 2]) -> bool {
    fits(p[0]) && fits(p[1])
}

/// Whether every coordinate of `points` is representable. Branch-free, so it vectorises.
#[inline]
pub(crate) fn all_fit(points: &[[i32; 2]]) -> bool {
    let (mut lo, mut hi) = (0i32, 0i32);
    for p in points {
        lo = lo.min(p[0]).min(p[1]);
        hi = hi.max(p[0]).max(p[1]);
    }
    lo >= MIN && hi <= MAX
}

/// Rounds a coordinate computed on the border to the nearest representable unit.
#[inline]
fn round_to_range(v: f64) -> i32 {
    // `as` saturates and maps NaN to 0, and the clamp keeps the result in range either way.
    (v.round() as i32).clamp(MIN, MAX)
}

/// One side of the representable box: `axis` 0 is x, 1 is y; `upper` selects `coordinate <= MAX` over
/// `coordinate >= MIN`.
#[derive(Clone, Copy)]
struct Border {
    axis: usize,
    upper: bool,
}

impl Border {
    const ALL: [Border; 4] = [
        Border { axis: 0, upper: false },
        Border { axis: 0, upper: true },
        Border { axis: 1, upper: false },
        Border { axis: 1, upper: true },
    ];

    #[inline]
    fn bound(self) -> i32 {
        if self.upper { MAX } else { MIN }
    }

    #[inline]
    fn inside(self, p: [i32; 2]) -> bool {
        if self.upper { p[self.axis] <= MAX } else { p[self.axis] >= MIN }
    }

    /// Where the edge `p`–`q`, which crosses this border, meets it.
    fn intersect(self, p: [i32; 2], q: [i32; 2]) -> [i32; 2] {
        let (a, b) = (self.axis, 1 - self.axis);
        let bound = self.bound();
        let t = (f64::from(bound) - f64::from(p[a])) / (f64::from(q[a]) - f64::from(p[a]));
        let other = f64::from(p[b]) + t * (f64::from(q[b]) - f64::from(p[b]));
        let mut out = [0; 2];
        out[a] = bound;
        out[b] = round_to_range(other);
        out
    }
}

/// Clips the closed `ring` (its last point connects back to its first) to the representable box with the
/// Sutherland–Hodgman algorithm, writing the result to `out`. `tmp` is scratch space.
///
/// A concave ring can come back with edges running along the border in both directions; they enclose no area, and
/// the triangulator handles them.
pub(crate) fn clip_ring(ring: &[[i32; 2]], out: &mut Vec<[i32; 2]>, tmp: &mut Vec<[i32; 2]>) {
    out.clear();
    out.extend_from_slice(ring);
    for border in Border::ALL {
        std::mem::swap(out, tmp);
        out.clear();
        let Some(&last) = tmp.last() else { return };
        let mut prev = last;
        for &cur in tmp.iter() {
            match (border.inside(prev), border.inside(cur)) {
                (true, true) => out.push(cur),
                (true, false) => out.push(border.intersect(prev, cur)),
                (false, true) => {
                    out.push(border.intersect(cur, prev));
                    out.push(cur);
                }
                (false, false) => {}
            }
            prev = cur;
        }
    }
}

/// The part of the segment `p`–`q` inside the representable box, as parameters `t0 <= t1` along it (Liang–Barsky),
/// or `None` if it misses the box.
fn clip_segment(p: [i32; 2], q: [i32; 2]) -> Option<(f64, f64)> {
    let (px, py) = (f64::from(p[0]), f64::from(p[1]));
    let (dx, dy) = (f64::from(q[0]) - px, f64::from(q[1]) - py);
    let (lo, hi) = (f64::from(MIN), f64::from(MAX));
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (dir, room) in [(-dx, px - lo), (dx, hi - px), (-dy, py - lo), (dy, hi - py)] {
        if dir == 0.0 {
            if room < 0.0 {
                return None;
            }
        } else {
            let r = room / dir;
            if dir < 0.0 {
                t0 = t0.max(r);
            } else {
                t1 = t1.min(r);
            }
        }
    }
    (t0 <= t1).then_some((t0, t1))
}

/// The point at parameter `t` along `p`–`q`, rounded into the representable box. `t` 0 and 1 return the endpoints
/// exactly.
fn lerp(p: [i32; 2], q: [i32; 2], t: f64) -> [i32; 2] {
    if t <= 0.0 {
        return [p[0].clamp(MIN, MAX), p[1].clamp(MIN, MAX)];
    }
    if t >= 1.0 {
        return [q[0].clamp(MIN, MAX), q[1].clamp(MIN, MAX)];
    }
    let at = |a: i32, b: i32| round_to_range(f64::from(a) + t * (f64::from(b) - f64::from(a)));
    [at(p[0], q[0]), at(p[1], q[1])]
}

/// Length of the segment `p`–`q`, in f64 so that long lines accumulate distance without drift.
#[inline]
pub(crate) fn seg_len(p: [i32; 2], q: [i32; 2]) -> f64 {
    let dx = f64::from(q[0]) - f64::from(p[0]);
    let dy = f64::from(q[1]) - f64::from(p[1]);
    (dx * dx + dy * dy).sqrt()
}

/// Clips a polyline to the representable box and calls `emit(run, dist)` for every maximal piece inside it, where
/// `dist` is the distance along the original line to the start of `run`. `run` is scratch space.
///
/// A closed ring is walked from a point outside the box, once around and back to that point, so every piece is an
/// open line that starts and ends on the border. Distances then continue past the ring's length for the part of
/// the walk that wraps around its first point, which keeps dashes continuous across that point.
pub(crate) fn clip_polyline(
    points: &[[i32; 2]],
    closed: bool,
    run: &mut Vec<[i32; 2]>,
    mut emit: impl FnMut(&[[i32; 2]], f64),
) {
    let n = points.len();
    if n < 2 {
        return;
    }
    let start = if closed { points.iter().position(|&p| !point_fits(p)).unwrap_or(0) } else { 0 };
    let segments = if closed { n } else { n - 1 };
    let at = |i: usize| points[(start + i) % n];
    let mut dist: f64 = points[..=start].windows(2).map(|w| seg_len(w[0], w[1])).sum();
    let mut run_dist = 0.0;
    run.clear();
    for i in 0..segments {
        let (p, q) = (at(i), at(i + 1));
        let len = seg_len(p, q);
        match clip_segment(p, q) {
            Some((t0, t1)) => {
                if run.is_empty() || t0 > 0.0 {
                    if !run.is_empty() {
                        emit(run, run_dist);
                        run.clear();
                    }
                    run.push(lerp(p, q, t0));
                    run_dist = dist + t0 * len;
                }
                run.push(lerp(p, q, t1));
                if t1 < 1.0 {
                    emit(run, run_dist);
                    run.clear();
                }
            }
            None => {
                if !run.is_empty() {
                    emit(run, run_dist);
                    run.clear();
                }
            }
        }
        dist += len;
    }
    if !run.is_empty() {
        emit(run, run_dist);
        run.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(points: &[[i32; 2]], closed: bool) -> Vec<(Vec<[i32; 2]>, f64)> {
        let mut out = Vec::new();
        clip_polyline(points, closed, &mut Vec::new(), |run, d| out.push((run.to_vec(), d)));
        out
    }

    #[test]
    fn all_fit_checks_both_axes_and_bounds() {
        assert!(all_fit(&[]));
        assert!(all_fit(&[[MIN, MAX], [0, 0]]));
        assert!(!all_fit(&[[0, 0], [MAX + 1, 0]]));
        assert!(!all_fit(&[[0, MIN - 1]]));
        assert!(!all_fit(&[[i32::MIN, i32::MAX]]));
    }

    #[test]
    fn segment_inside_is_unchanged() {
        assert_eq!(runs(&[[0, 0], [10, 0], [10, 10]], false), vec![(vec![[0, 0], [10, 0], [10, 10]], 0.0)]);
    }

    #[test]
    fn segment_crossing_the_border_is_cut_on_its_line() {
        let r = runs(&[[0, 0], [40_000, 0], [40_000, 10]], false);
        assert_eq!(r, vec![(vec![[0, 0], [MAX, 0]], 0.0)]);
        // A slanted edge keeps its slope: y = x / 2.
        let r = runs(&[[0, 0], [40_000, 20_000]], false);
        assert_eq!(r, vec![(vec![[0, 0], [MAX, 16_384]], 0.0)]);
    }

    #[test]
    fn line_that_leaves_and_returns_makes_two_runs_with_true_distances() {
        let r = runs(&[[0, 0], [50_000, 0], [50_000, 100], [0, 100]], false);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0], (vec![[0, 0], [MAX, 0]], 0.0));
        assert_eq!(r[1].0, vec![[MAX, 100], [0, 100]]);
        let expected = 50_000.0 + 100.0 + (50_000.0 - f64::from(MAX));
        assert!((r[1].1 - expected).abs() < 1e-6);
    }

    #[test]
    fn segment_missing_the_box_emits_nothing() {
        assert!(runs(&[[40_000, 0], [40_000, 100]], false).is_empty());
        assert!(runs(&[[i32::MIN, i32::MIN], [i32::MIN, i32::MAX]], false).is_empty());
    }

    #[test]
    fn extreme_coordinates_do_not_overflow() {
        let r = runs(&[[i32::MIN, 0], [i32::MAX, 0]], false);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0, vec![[MIN, 0], [MAX, 0]]);
        let r = runs(&[[i32::MIN, i32::MIN], [i32::MAX, i32::MAX]], false);
        assert_eq!(r[0].0, vec![[MIN, MIN], [MAX, MAX]]);
    }

    #[test]
    fn closed_ring_is_walked_from_an_outside_point() {
        // A square whose right side is outside the box.
        let ring = [[0, 0], [40_000, 0], [40_000, 10], [0, 10]];
        let r = runs(&ring, true);
        assert_eq!(r.len(), 1);
        // Starts at the border on the way back, wraps through the first point, and ends at the border again.
        assert_eq!(r[0].0, vec![[MAX, 10], [0, 10], [0, 0], [MAX, 0]]);
        let expected = 40_000.0 + 10.0 + (40_000.0 - f64::from(MAX));
        assert!((r[0].1 - expected).abs() < 1e-6);
    }

    #[test]
    fn ring_clip_keeps_inside_part() {
        let (mut out, mut tmp) = (Vec::new(), Vec::new());
        clip_ring(&[[0, 0], [40_000, 0], [40_000, 10], [0, 10]], &mut out, &mut tmp);
        assert_eq!(out, vec![[0, 0], [MAX, 0], [MAX, 10], [0, 10]]);
        clip_ring(&[[40_000, 0], [50_000, 0], [50_000, 10]], &mut out, &mut tmp);
        assert!(out.is_empty());
        clip_ring(&[], &mut out, &mut tmp);
        assert!(out.is_empty());
    }

    #[test]
    fn ring_clip_of_huge_square_is_the_box() {
        let (mut out, mut tmp) = (Vec::new(), Vec::new());
        let big = [[i32::MIN, i32::MIN], [i32::MAX, i32::MIN], [i32::MAX, i32::MAX], [i32::MIN, i32::MAX]];
        clip_ring(&big, &mut out, &mut tmp);
        let mut sorted = out.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, vec![[MIN, MIN], [MIN, MAX], [MAX, MIN], [MAX, MAX]]);
    }
}
