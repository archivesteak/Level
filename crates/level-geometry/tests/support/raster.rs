//! Tiny CPU rasterisers for checking geometry: they sample triangles and polygons on a grid of points.
//!
//! - [`ExactGrid`] is for fills. Its samples sit at half-unit offsets from the integer vertices and all tests are
//!   exact integer arithmetic, with ties broken by one consistent rule. Every sample inside a triangulated polygon
//!   is therefore inside exactly one of its triangles, so polygon and triangulation can be compared sample by
//!   sample with no tolerance.
//! - [`Grid`] is for lines, whose vertices are floating-point once the shader contract is applied.

/// A grid of sample points for integer geometry.
///
/// Sample `(i, j)` sits at `(x0 + i·step + ½, y0 + j·step + ½)` and stands for a `step × step` block. Coordinates are
/// doubled internally, so samples have odd and vertices even coordinates and a sample never lies on a vertex. A
/// sample that lies exactly on an edge is treated as if it were nudged right by an infinitesimal amount.
#[derive(Clone, Copy, Debug)]
pub struct ExactGrid {
    x0: i64,
    y0: i64,
    step: i64,
    pub w: usize,
    pub h: usize,
}

impl ExactGrid {
    /// A grid covering `[min, max]` with at most about `max_samples` samples.
    pub fn covering(min: [i32; 2], max: [i32; 2], max_samples: usize) -> Self {
        let (wu, hu) = (i64::from(max[0]) - i64::from(min[0]) + 1, i64::from(max[1]) - i64::from(min[1]) + 1);
        let mut step = 1i64;
        while (wu / step + 1) * (hu / step + 1) > max_samples as i64 {
            step += 1;
        }
        Self {
            x0: i64::from(min[0]),
            y0: i64::from(min[1]),
            step,
            w: (wu / step + 1) as usize,
            h: (hu / step + 1) as usize,
        }
    }

    /// Area of one sample's block.
    pub fn sample_area(&self) -> i64 {
        self.step * self.step
    }

    /// Doubled y of row `j`.
    fn row_y(&self, j: usize) -> i64 {
        2 * (self.y0 + j as i64 * self.step) + 1
    }

    /// Rows whose samples an edge from `a` to `b` (doubled) crosses: `[lo, hi)`.
    fn edge_rows(&self, a: [i64; 2], b: [i64; 2]) -> (usize, usize) {
        let (ymin, ymax) = (a[1].min(b[1]), a[1].max(b[1]));
        let base = 2 * self.y0 + 1;
        let span = 2 * self.step;
        // Y_j > ymin  <=>  j > (ymin - base) / span;  Y_j < ymax  <=>  j < (ymax - base) / span.
        let lo = (ymin - base).div_euclid(span) + 1;
        let hi = ceil_div(i128::from(ymax - base), i128::from(span)) as i64;
        (lo.clamp(0, self.h as i64) as usize, hi.clamp(0, self.h as i64) as usize)
    }

    /// Index of the first sample in a row at doubled height `y` that is not left of where the edge `a`–`b` crosses
    /// it: samples before it have the crossing strictly to their right.
    fn first_right_of(&self, a: [i64; 2], b: [i64; 2], y: i64) -> usize {
        // Crossing x = num / den with den > 0.
        let (mut num, mut den) = (
            i128::from(a[0]) * i128::from(b[1] - a[1]) + i128::from(y - a[1]) * i128::from(b[0] - a[0]),
            i128::from(b[1] - a[1]),
        );
        if den < 0 {
            num = -num;
            den = -den;
        }
        // Smallest i with 2·x0 + 1 + 2·step·i >= num / den.
        let i = ceil_div(num - i128::from(2 * self.x0 + 1) * den, i128::from(2 * self.step) * den);
        i.clamp(0, self.w as i128) as usize
    }

    /// For every sample, whether it is inside the polygon made of `rings` (even-odd rule).
    pub fn polygon(&self, rings: &[&[[i32; 2]]]) -> Vec<bool> {
        let stride = self.w + 1;
        let mut toggles = vec![0u8; self.h * stride];
        for ring in rings {
            let Some(&last) = ring.last() else { continue };
            let mut prev = dbl(last);
            for &p in *ring {
                let cur = dbl(p);
                let (lo, hi) = self.edge_rows(prev, cur);
                for j in lo..hi {
                    toggles[j * stride + self.first_right_of(prev, cur, self.row_y(j))] ^= 1;
                }
                prev = cur;
            }
        }
        let mut inside = vec![false; self.w * self.h];
        for j in 0..self.h {
            // A sample is inside if an odd number of crossings lie to its right.
            let mut parity = 0u8;
            for i in (0..self.w).rev() {
                parity ^= toggles[j * stride + i + 1];
                inside[j * self.w + i] = parity == 1;
            }
        }
        inside
    }

    /// For every sample, how many of the triangles `indices` (into `vertices`) contain it.
    pub fn triangles(&self, vertices: &[[i16; 2]], indices: &[u32]) -> Vec<u16> {
        let stride = self.w + 1;
        let mut diff = vec![0i32; self.h * stride];
        for t in indices.chunks_exact(3) {
            let v = [0, 1, 2].map(|k| {
                let p = vertices[t[k] as usize];
                dbl([i32::from(p[0]), i32::from(p[1])])
            });
            let (lo, hi) = self.edge_rows(
                [0, v.iter().map(|p| p[1]).min().unwrap_or(0)],
                [0, v.iter().map(|p| p[1]).max().unwrap_or(0)],
            );
            for j in lo..hi {
                let y = self.row_y(j);
                let mut cuts = [0usize; 3];
                let mut n = 0;
                for k in 0..3 {
                    let (a, b) = (v[k], v[(k + 1) % 3]);
                    if (a[1] < y) != (b[1] < y) {
                        cuts[n] = self.first_right_of(a, b, y);
                        n += 1;
                    }
                }
                assert_eq!(n, 2, "a row crosses a triangle's outline twice");
                let (from, to) = (cuts[0].min(cuts[1]), cuts[0].max(cuts[1]));
                diff[j * stride + from] += 1;
                diff[j * stride + to] -= 1;
            }
        }
        let mut counts = vec![0u16; self.w * self.h];
        for j in 0..self.h {
            let mut c = 0i32;
            for i in 0..self.w {
                c += diff[j * stride + i];
                counts[j * self.w + i] = c as u16;
            }
        }
        counts
    }
}

fn dbl(p: [i32; 2]) -> [i64; 2] {
    [2 * i64::from(p[0]), 2 * i64::from(p[1])]
}

fn ceil_div(a: i128, b: i128) -> i128 {
    debug_assert!(b > 0);
    -((-a).div_euclid(b))
}

/// A grid of sample points for floating-point geometry.
///
/// Sample `(i, j)` sits at the centre of cell `(i, j)`, nudged by a tiny irrational offset so that it practically
/// never lies exactly on an edge.
#[derive(Clone, Copy, Debug)]
pub struct Grid {
    pub x0: f64,
    pub y0: f64,
    pub step: f64,
    pub w: usize,
    pub h: usize,
}

impl Grid {
    /// A grid covering `[min, max]` with samples `step` apart.
    pub fn covering(min: [f64; 2], max: [f64; 2], step: f64) -> Self {
        let w = ((max[0] - min[0]) / step).ceil().max(1.0) as usize;
        let h = ((max[1] - min[1]) / step).ceil().max(1.0) as usize;
        Self { x0: min[0], y0: min[1], step, w, h }
    }

    fn jitter(&self) -> [f64; 2] {
        [self.step * 1.37e-3 * std::f64::consts::SQRT_2, self.step * 2.91e-3 * std::f64::consts::FRAC_1_PI]
    }

    /// Position of sample `(i, j)`.
    pub fn sample(&self, i: usize, j: usize) -> [f64; 2] {
        let o = self.jitter();
        [self.x0 + (i as f64 + 0.5) * self.step + o[0], self.y0 + (j as f64 + 0.5) * self.step + o[1]]
    }

    /// Area of one cell.
    pub fn cell_area(&self) -> f64 {
        self.step * self.step
    }

    /// Marks every sample inside `tri` in `cells` (one byte per sample, row-major), counting up to 255.
    pub fn fill_triangle(&self, tri: [[f64; 2]; 3], cells: &mut [u8]) {
        let o = self.jitter();
        let ys = tri.map(|p| p[1]);
        let ymin = ys.iter().copied().fold(f64::INFINITY, f64::min);
        let ymax = ys.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        // Row j is at y0 + (j + 0.5)·step + o.
        let row = |y: f64| (y - self.y0 - o[1]) / self.step - 0.5;
        let lo = (row(ymin).floor() + 1.0).max(0.0) as usize;
        let hi = (row(ymax).ceil()).clamp(0.0, self.h as f64) as usize;
        for j in lo..hi {
            let y = self.y0 + (j as f64 + 0.5) * self.step + o[1];
            let mut xs = [0.0f64; 3];
            let mut n = 0;
            for k in 0..3 {
                let (a, b) = (tri[k], tri[(k + 1) % 3]);
                if (a[1] < y) != (b[1] < y) {
                    xs[n] = a[0] + (y - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
                    n += 1;
                }
            }
            if n != 2 {
                continue;
            }
            let (xa, xb) = (xs[0].min(xs[1]), xs[0].max(xs[1]));
            let col = |x: f64| (x - self.x0 - o[0]) / self.step - 0.5;
            let from = (col(xa).floor() + 1.0).max(0.0) as usize;
            let to = col(xb).ceil().clamp(0.0, self.w as f64) as usize;
            for c in &mut cells[j * self.w + from.min(to)..j * self.w + to] {
                *c = c.saturating_add(1);
            }
        }
    }
}
