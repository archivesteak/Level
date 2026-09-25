//! Errors reported by the tessellators.

/// Why a polygon could not be tessellated.
///
/// Degenerate input (empty or zero-area rings, duplicate or collinear points, touching holes) is never an error:
/// it simply produces fewer triangles, or none. Errors are reserved for input that is too large to process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum GeometryError {
    /// One polygon has more vertices than a single tessellation supports.
    #[error("polygon has {count} vertices, more than the supported {max}")]
    TooManyVertices {
        /// Vertices in the polygon, after duplicate points were removed.
        count: usize,
        /// The largest supported count, [`MAX_POLYGON_VERTICES`](crate::MAX_POLYGON_VERTICES).
        max: usize,
    },
    /// The output buffer is too full: the new vertices could not be addressed with 32-bit indices.
    #[error("the vertex buffer is full: {len} vertices plus {needed} more exceeds 32-bit indices")]
    BufferFull {
        /// Vertices already in the buffer.
        len: usize,
        /// Vertices the polygon needs.
        needed: usize,
    },
}
