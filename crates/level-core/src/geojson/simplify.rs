//! Douglas–Peucker simplification, done once for every zoom level.
//!
//! Instead of simplifying a line again for each zoom, [`mark_importance`] runs Douglas–Peucker once, at the finest
//! tolerance, and records for each point the tolerance below which it is kept: its **importance**. Simplifying at
//! any coarser tolerance `t` is then a filter, keeping the points whose importance exceeds `t²`.
//!
//! A point's importance is its distance from the chord that Douglas–Peucker splits at it, capped by the importance of
//! that chord's two ends. The cap makes the filter give exactly what Douglas–Peucker gives at `t`: the algorithm only
//! splits at a point if it split at the ends of its chord first, so a point is kept at `t` exactly when it and every
//! chord end above it are further than `t` from their chords.

/// A projected point (Web Mercator, 0..1) and its importance: the squared tolerance below which simplification keeps
/// it. Points that are always kept (the ends of a line, points added by clipping) have [`ALWAYS`]; points no
/// tolerance keeps have 0.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Pt {
    pub x: f64,
    pub y: f64,
    pub importance: f64,
}

impl Pt {
    /// A point with importance 0.
    pub fn new(x: f64, y: f64) -> Self {
        Self { x, y, importance: 0.0 }
    }

    /// The coordinate along `axis` (0: x, 1: y).
    #[inline]
    pub fn at(&self, axis: usize) -> f64 {
        if axis == 0 { self.x } else { self.y }
    }
}

/// The importance that keeps a point at every tolerance.
pub(crate) const ALWAYS: f64 = f64::INFINITY;

/// Marks the importance of every point of a line, or of a closed ring (first point repeated at the end), for
/// simplification at squared tolerances of at least `sq_tolerance`. Points closer than that to their chord keep
/// importance 0; the two ends get [`ALWAYS`].
pub(crate) fn mark_importance(points: &mut [Pt], sq_tolerance: f64) {
    let Some(last) = points.len().checked_sub(1) else { return };
    for p in points.iter_mut() {
        p.importance = 0.0;
    }
    points[0].importance = ALWAYS;
    points[last].importance = ALWAYS;
    // Chords still to split, by their end points. A stack, so long lines can't overflow the call stack.
    let mut chords = vec![(0, last)];
    while let Some((first, last)) = chords.pop() {
        if last <= first + 1 {
            continue;
        }
        let (a, b) = (points[first], points[last]);
        let mid = (first + last) / 2;
        let mut farthest: Option<usize> = None;
        let mut max = sq_tolerance;
        for (i, p) in points.iter().enumerate().take(last).skip(first + 1) {
            let d = sq_segment_distance(p, &a, &b);
            // Ties go to the point nearest the middle, which keeps the recursion balanced.
            let better = match farthest {
                None => d > max,
                Some(best) => d > max || (d == max && i.abs_diff(mid) < best.abs_diff(mid)),
            };
            if better {
                farthest = Some(i);
                max = d;
            }
        }
        if let Some(i) = farthest {
            points[i].importance = max.min(a.importance).min(b.importance);
            chords.push((i, last));
            chords.push((first, i));
        }
    }
}

/// The squared distance from `p` to the segment `a`–`b` (to `a`, if the segment has no length).
pub(crate) fn sq_segment_distance(p: &Pt, a: &Pt, b: &Pt) -> f64 {
    let (mut x, mut y) = (a.x, a.y);
    let (dx, dy) = (b.x - x, b.y - y);
    if dx != 0.0 || dy != 0.0 {
        let t = ((p.x - x) * dx + (p.y - y) * dy) / (dx * dx + dy * dy);
        if t > 1.0 {
            (x, y) = (b.x, b.y);
        } else if t > 0.0 {
            x += dx * t;
            y += dy * t;
        }
    }
    let (dx, dy) = (p.x - x, p.y - y);
    dx * dx + dy * dy
}

/// The length of a line.
pub(crate) fn length(points: &[Pt]) -> f64 {
    points.windows(2).map(|w| (w[1].x - w[0].x).hypot(w[1].y - w[0].y)).sum()
}

/// The area of a ring (closed or not), unsigned.
pub(crate) fn area(points: &[Pt]) -> f64 {
    let n = points.len();
    let doubled: f64 = (0..n)
        .map(|i| {
            let (a, b) = (&points[i], &points[(i + 1) % n]);
            a.x * b.y - b.x * a.y
        })
        .sum();
    (doubled / 2.0).abs()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(points: &[[f64; 2]]) -> Vec<Pt> {
        points.iter().map(|&[x, y]| Pt::new(x, y)).collect()
    }

    /// Plain recursive Douglas–Peucker at `tolerance`, for comparison: the indices it keeps.
    fn reference(points: &[Pt], tolerance: f64) -> Vec<usize> {
        fn split(points: &[Pt], first: usize, last: usize, sq: f64, keep: &mut Vec<usize>) {
            let mut best = None;
            let mut max = sq;
            let mid = (first + last) / 2;
            for i in first + 1..last {
                let d = sq_segment_distance(&points[i], &points[first], &points[last]);
                let better = match best {
                    None => d > max,
                    Some(b) => d > max || (d == max && i.abs_diff(mid) < usize::abs_diff(b, mid)),
                };
                if better {
                    best = Some(i);
                    max = d;
                }
            }
            if let Some(i) = best {
                split(points, first, i, sq, keep);
                keep.push(i);
                split(points, i, last, sq, keep);
            }
        }
        let mut keep = vec![0];
        split(points, 0, points.len() - 1, tolerance * tolerance, &mut keep);
        keep.push(points.len() - 1);
        keep
    }

    fn kept(points: &[Pt], tolerance: f64) -> Vec<usize> {
        let sq = tolerance * tolerance;
        points.iter().enumerate().filter(|(_, p)| p.importance > sq).map(|(i, _)| i).collect()
    }

    #[test]
    fn a_hand_made_line() {
        // A zigzag whose peaks stand 1, 3 and 0.5 above a straight run.
        let mut points = line(&[[0.0, 0.0], [1.0, 1.0], [2.0, 0.0], [3.0, 3.0], [4.0, 0.0], [5.0, 0.5], [6.0, 0.0]]);
        mark_importance(&mut points, 0.01);
        assert_eq!(points[0].importance, ALWAYS);
        assert_eq!(points[6].importance, ALWAYS);
        // The highest peak goes first, at its squared distance from the chord (0,0)–(6,0). Then the valleys, √2 from
        // the chords (0,0)–(3,3) and (3,3)–(6,0); then the low peaks, capped by their chords' ends.
        let importance: Vec<f64> = points.iter().map(|p| p.importance).collect();
        assert_eq!(importance, [ALWAYS, 1.0, 2.0, 9.0, 2.0, 0.25, ALWAYS]);
        assert_eq!(kept(&points, 2.0), [0, 3, 6]);
        assert_eq!(kept(&points, 1.2), [0, 2, 3, 4, 6]);
        assert_eq!(kept(&points, 0.9), [0, 1, 2, 3, 4, 6]);
        assert_eq!(kept(&points, 0.1), [0, 1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn matches_douglas_peucker_at_every_tolerance() {
        // A deterministic wiggly line.
        let mut state = 7u64;
        let mut next = || {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 11) as f64 / (1u64 << 53) as f64
        };
        let mut points: Vec<Pt> = (0..400).map(|i| Pt::new(f64::from(i) * 0.01, next() * 0.3)).collect();
        mark_importance(&mut points, 1e-10);
        for tolerance in [1e-4, 1e-3, 0.01, 0.03, 0.1, 0.2, 0.5] {
            assert_eq!(kept(&points, tolerance), reference(&points, tolerance), "at {tolerance}");
        }
    }

    #[test]
    fn rings_and_degenerate_input() {
        // A closed square: the far corner is kept first (distance to the start point).
        let mut ring = line(&[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0], [0.0, 0.0]]);
        mark_importance(&mut ring, 0.0);
        let importance: Vec<f64> = ring.iter().map(|p| p.importance).collect();
        assert_eq!(importance, [ALWAYS, 0.5, 2.0, 0.5, ALWAYS]);
        assert!(ring.iter().all(|p| p.importance > 0.0));
        assert_eq!(area(&ring), 1.0);
        assert_eq!(area(&ring[..4]), 1.0, "open or closed");
        assert_eq!(length(&ring), 4.0);
        let mut empty: Vec<Pt> = Vec::new();
        mark_importance(&mut empty, 0.0);
        let mut one = line(&[[1.0, 1.0]]);
        mark_importance(&mut one, 0.0);
        assert_eq!(one[0].importance, ALWAYS);
        // Repeated points never split.
        let mut same = line(&[[1.0, 1.0], [1.0, 1.0], [1.0, 1.0]]);
        mark_importance(&mut same, 0.0);
        assert_eq!(same[1].importance, 0.0);
    }

    #[test]
    fn segment_distances() {
        let (a, b) = (Pt::new(0.0, 0.0), Pt::new(4.0, 0.0));
        assert_eq!(sq_segment_distance(&Pt::new(2.0, 3.0), &a, &b), 9.0);
        assert_eq!(sq_segment_distance(&Pt::new(-3.0, 4.0), &a, &b), 25.0, "before the start");
        assert_eq!(sq_segment_distance(&Pt::new(7.0, 4.0), &a, &b), 25.0, "past the end");
        assert_eq!(sq_segment_distance(&Pt::new(3.0, 4.0), &a, &a), 25.0, "a segment without length");
    }
}
