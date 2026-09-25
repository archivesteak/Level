//! The Felzenszwalb–Huttenlocher Euclidean distance transform, encoding a coverage bitmap as a signed distance
//! field.
//!
//! This is the algorithm of `sdf_glyph_renderer` (`BitmapGlyph::render_sdf` followed by `clamp_to_u8`), ported so
//! that it costs less than half as much while producing the same bytes (tests compare it with the crate on every
//! glyph of the test fonts):
//! - scratch buffers are reused instead of allocated for every row and column;
//! - rows and columns whose transform cannot change anything (all "far", or all zero) are skipped;
//! - the initial squared distances come from a 256-entry table of the same formula;
//! - distances are scaled by `1 / radius`, exactly equal to dividing for the power-of-two radius in use;
//! - parabola intersections multiply by a tabulated reciprocal instead of dividing, taking the division off the
//!   critical path. That can move an intersection by an ulp, which only matters when two parabolas (nearly) tie,
//!   where both give (nearly) the same distance; no glyph of the test fonts changes by a single byte.
//!
//! Reference: P. Felzenszwalb, D. Huttenlocher, "Distance Transforms of Sampled Functions", Theory of Computing 8
//! (2012).

/// Reusable buffers for [`DistanceTransform::encode`].
#[derive(Debug, Default)]
pub(crate) struct DistanceTransform {
    /// Squared distance to the shape, for texels outside it.
    outer: Vec<f64>,
    /// Squared distance to the outside, for texels inside the shape.
    inner: Vec<f64>,
    /// One row or column of input values.
    values: Vec<f64>,
    /// Positions of the parabolas in the lower envelope.
    vertices: Vec<usize>,
    /// Boundaries between the parabolas of the lower envelope.
    boundaries: Vec<f64>,
    /// `1 / (2d)` for each distance `d` between parabola roots (index 0 unused).
    reciprocals: Vec<f64>,
}

/// "Infinitely far": `f64::MAX` rather than infinity, so `MAX − MAX` is 0 and never NaN.
const FAR: f64 = f64::MAX;

/// Initial squared distance of each coverage value, outside the shape: partially covered texels count as sub-texel
/// distances from the edge, coverage `a` below one half being outside by `0.5 − a`.
const OUTER: [f64; 256] = initial_distances(true);
/// Initial squared distance of each coverage value, inside the shape: above one half, inside by `a − 0.5`.
const INNER: [f64; 256] = initial_distances(false);

/// `max(0, 0.5 − a)²` (outer) or `max(0, a − 0.5)²` (inner) for `a` = byte / 255, and FAR for no coverage (outer)
/// or full coverage (inner): the per-texel formulas of `sdf_glyph_renderer`, evaluated once.
const fn initial_distances(outer: bool) -> [f64; 256] {
    let mut table = [0.0; 256];
    let mut byte = 0;
    while byte < 256 {
        let coverage = byte as f64 / 255.0;
        let distance = if outer { 0.5 - coverage } else { coverage - 0.5 };
        table[byte] = if (outer && byte == 0) || (!outer && byte == 255) {
            FAR
        } else if distance > 0.0 {
            distance * distance
        } else {
            0.0
        };
        byte += 1;
    }
    table
}

impl DistanceTransform {
    /// Encodes the coverage `alpha` (`width × height` bytes, 255 = fully inside) as a signed distance field of
    /// `radius` texels, writing `width × height` bytes to `out`: 0 is `radius × (1 − cutoff)` or more outside,
    /// `255 × (1 − cutoff)` is the edge, 255 is `radius × cutoff` or more inside.
    ///
    /// Distances are scaled by `1 / radius`, which equals dividing by it when `radius` is a power of two, as
    /// [`SDF_RADIUS`](crate::SDF_RADIUS) is.
    pub(crate) fn encode(
        &mut self,
        alpha: &[u8],
        width: usize,
        height: usize,
        radius: f64,
        cutoff: f64,
        out: &mut Vec<u8>,
    ) {
        debug_assert_eq!(alpha.len(), width * height);
        let Self { outer, inner, values, vertices, boundaries, reciprocals } = self;
        outer.clear();
        inner.clear();
        outer.extend(alpha.iter().map(|&a| OUTER[usize::from(a)]));
        inner.extend(alpha.iter().map(|&a| INNER[usize::from(a)]));

        let longest = width.max(height);
        values.resize(longest, 0.0);
        vertices.resize(longest, 0);
        boundaries.resize(longest + 1, 0.0);
        if reciprocals.len() < longest {
            let start = reciprocals.len();
            reciprocals.extend((start..longest).map(|d| 1.0 / (2 * d) as f64));
        }
        let mut tables = Tables { values, vertices, boundaries, reciprocals };
        // The transform of a line that is all FAR stays all FAR, and of a line that is all 0 stays all 0, so those
        // lines are skipped. Columns first, then rows, as in the separable algorithm.
        for (grid, unchanged) in [(&mut *outer, FAR), (&mut *inner, 0.0)] {
            for x in 0..width {
                if (0..height).any(|y| grid[y * width + x] != unchanged) {
                    tables.transform_line(grid, x, width, height);
                }
            }
            for y in 0..height {
                if grid[y * width..(y + 1) * width].iter().any(|&value| value != unchanged) {
                    tables.transform_line(grid, y * width, 1, width);
                }
            }
        }

        let scale = 1.0 / radius;
        out.clear();
        out.extend(outer.iter().zip(inner.iter()).map(|(&outer, &inner)| {
            let distance = ((outer.sqrt() - inner.sqrt()) * scale).clamp(-1.0, 1.0);
            // Saturating float-to-int conversion, as in `clamp_to_u8`.
            (255.0 - 255.0 * (distance + cutoff)) as u8
        }));
    }
}

/// The scratch buffers of one transform.
struct Tables<'a> {
    values: &'a mut [f64],
    vertices: &'a mut [usize],
    boundaries: &'a mut [f64],
    reciprocals: &'a [f64],
}

impl Tables<'_> {
    /// One-dimensional squared distance transform of `grid[offset + q × step]` for `q` in `0..size`, in place.
    ///
    /// Computes `min over p of (q − p)² + f(p)` through the lower envelope of the parabolas rooted at each `p`.
    fn transform_line(&mut self, grid: &mut [f64], offset: usize, step: usize, size: usize) {
        let values = &mut self.values[..size];
        for (value, &cell) in values.iter_mut().zip(grid[offset..].iter().step_by(step)) {
            *value = cell;
        }
        let vertices = &mut self.vertices[..size];
        let boundaries = &mut self.boundaries[..=size];
        let mut k = 0;
        vertices[0] = 0;
        boundaries[0] = f64::MIN;
        boundaries[1] = f64::MAX;
        for q in 1..size {
            let q2 = (q * q) as f64;
            let value = values[q];
            loop {
                let vertex = vertices[k];
                let vertex2 = (vertex * vertex) as f64;
                let intersection = ((value + q2) - (values[vertex] + vertex2)) * self.reciprocals[q - vertex];
                // With FAR in place of infinity the intersection is always above f64::MIN, so k never drops below
                // 0; the `k > 0` check only makes that explicit.
                if intersection <= boundaries[k] && k > 0 {
                    k -= 1;
                } else {
                    k += 1;
                    vertices[k] = q;
                    boundaries[k] = intersection;
                    boundaries[k + 1] = f64::MAX;
                    break;
                }
            }
        }
        k = 0;
        for (q, cell) in grid[offset..].iter_mut().step_by(step).take(size).enumerate() {
            let position = q as f64;
            while boundaries[k + 1] < position {
                k += 1;
            }
            let vertex = vertices[k];
            let distance = position - vertex as f64;
            *cell = distance * distance + values[vertex];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A deterministic pseudo-random coverage bitmap with solid shapes and anti-aliased edges.
    fn coverage(width: usize, height: usize, seed: u32) -> Vec<u8> {
        let mut state = seed.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let (cx, cy) = (width as f32 / 2.0, height as f32 / 2.0);
        let r = (width.min(height) as f32 / 3.0).max(1.0);
        (0..width * height)
            .map(|i| {
                let (x, y) = ((i % width) as f32 + 0.5, (i / width) as f32 + 0.5);
                let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() - r;
                let noise = (next() % 7) as f32 / 10.0;
                ((0.5 - d + noise - 0.3).clamp(0.0, 1.0) * 255.0).round() as u8
            })
            .collect()
    }

    #[test]
    fn matches_sdf_glyph_renderer_exactly() {
        let mut transform = DistanceTransform::default();
        let mut out = Vec::new();
        for (index, (width, height)) in
            [(1, 1), (13, 13), (20, 35), (44, 18), (60, 61), (3, 50)].into_iter().enumerate()
        {
            let buffer = 6.min(width / 2).min(height / 2);
            for alpha in [coverage(width, height, index as u32), vec![0; width * height], vec![255; width * height]] {
                transform.encode(&alpha, width, height, 8.0, 0.25, &mut out);
                let reference = sdf_glyph_renderer::BitmapGlyph::new(
                    alpha.clone(),
                    width - 2 * buffer,
                    height - 2 * buffer,
                    buffer,
                )
                .unwrap()
                .render_sdf(8);
                let reference = sdf_glyph_renderer::clamp_to_u8(&reference, 0.25).unwrap();
                assert_eq!(out, reference, "{width}×{height}");
            }
        }
    }

    #[test]
    fn initial_distance_tables_match_the_formulas() {
        for a in 0..=255u8 {
            let outer = if a == 0 { FAR } else { 0f64.max(0.5 - f64::from(a) / 255.0).powi(2) };
            let inner = if a == 255 { FAR } else { 0f64.max(f64::from(a) / 255.0 - 0.5).powi(2) };
            assert_eq!(OUTER[usize::from(a)].to_bits(), outer.to_bits(), "{a}");
            assert_eq!(INNER[usize::from(a)].to_bits(), inner.to_bits(), "{a}");
        }
    }

    #[test]
    fn empty_and_full_bitmaps() {
        let mut transform = DistanceTransform::default();
        let mut out = Vec::new();
        transform.encode(&[], 0, 0, 8.0, 0.25, &mut out);
        assert!(out.is_empty());
        transform.encode(&[0; 12], 4, 3, 8.0, 0.25, &mut out);
        assert_eq!(out, [0; 12]);
        transform.encode(&[255; 12], 4, 3, 8.0, 0.25, &mut out);
        assert_eq!(out, [255; 12]);
    }
}
