//! Level geometry: polygon triangulation and width-independent line extrusion for GPU rendering.
//!
//! Two reusable tessellators turn tile geometry into vertex and index buffers that are uploaded as they are:
//!
//! - [`FillTessellator`] triangulates polygons with holes (earcut) into [`FillBuffers`].
//! - [`LineTessellator`] extrudes polylines and polygon outlines into [`LineBuffers`]. The geometry does not depend
//!   on the line width, which is a shader uniform, so zooming never re-tessellates and a casing reuses the buffer
//!   of the line it outlines.
//!
//! Keep one of each per worker thread: they own their scratch memory, so tessellating a tile does not allocate
//! beyond the growth of the output buffers.
//!
//! # Conventions
//!
//! - **Input** is in MVT tile units: `[x, y]` as `i32`, extent 4096, y pointing down. Tiles carry a buffer of about
//!   64 units, so coordinates run from about -64 to 4160, but any `i32` is accepted.
//! - **Vertex positions** are `i16` tile units, which is exact for tile data. Input beyond the `i16` range is
//!   clipped to it, never clamped: edges keep their direction, and only the new points on the border (±32767, far
//!   outside any tile) are rounded to whole units.
//! - **Indices** are `u32` and absolute within their buffer, because the renderer always draws with base vertex 0:
//!   GLES 3.0 cannot offset indices. The tessellators return the range of vertices each call appended.
//! - **Winding.** Every triangle has positive signed area `(b - a) × (c - a)` in tile coordinates, so it appears
//!   clockwise on screen with y down, and no triangle is degenerate. Line triangles keep that orientation at every
//!   line width.
//! - **Degenerate input** is never an error and never panics: duplicate points, zero-area rings, collinear points,
//!   hairpin turns and single-point lines produce fewer triangles or none.
//!
//! # Line geometry
//!
//! Each segment is a rectangle of two triangles whose four vertices sit on the segment's endpoints and are extruded
//! along its normal. Joins fill only the wedge on the outer side of a turn; on the inner side, neighbouring
//! rectangles overlap. Every join and cap is a fan around a centre vertex on the joint:
//!
//! | | Geometry | Extra vertices |
//! |---|---|---|
//! | [`LineJoin::Miter`] | two triangles out to the miter tip | centre, tip |
//! | [`LineJoin::Bevel`] | one triangle across the outer corners | centre |
//! | [`LineJoin::Round`] | a fan in steps of at most π/8 | centre, rim |
//! | [`LineCap::Butt`] | nothing | none |
//! | [`LineCap::Square`] | the end vertices move half a width outwards | none |
//! | [`LineCap::Round`] | a half-circle fan in 8 steps | centre, rim |
//!
//! Because nothing is extruded on the inner side of a turn, the geometry stays correct at every width: very short
//! segments next to sharp turns, and 180° hairpins, cannot produce the spikes that shared inner miter vertices do,
//! so no width-dependent limiting (as in Galileo) is needed. The only vertices further than half a width from the
//! line are miter tips, which the miter limit bounds (at most [`MAX_MITER_LIMIT`] ≈ 2.02 half-widths), and square
//! cap corners (√2 half-widths). A consequence of the overlap is that a translucent line must be drawn once per
//! pixel (with the stencil) or it blends twice on the inside of turns.
//!
//! Consecutive segments whose quantised normals are equal share their vertices and need no join. A turn that is
//! exactly straight (collinear points) merges the two segments into one.
//!
//! # Shader contract
//!
//! [`LineVertex`] is 12 bytes: `pos` (`Sint16x2`), `extrude` (`Sint8x2`), `side` (`Sint8`), `flags` (`Uint8`) and
//! `dist` (`Float32`). Extrusion happens in tile space, before the tile matrix, so map rotation is handled by the
//! matrix:
//!
//! ```text
//! world_tile_pos = pos + (extrude / 63) * half_width_px * tile_units_per_px
//! clip_pos       = tile_matrix * vec4(world_tile_pos, 0, 1)
//! ```
//!
//! `side` is `+1` or `-1` on the outline and `0` at centre vertices. Interpolated, `|side| * half_width_px` is the
//! fragment's distance from the centreline, in pixels, which drives the antialiasing. For example, in WGSL:
//!
//! ```wgsl
//! // Vertex stage. Bytes 4..8 are read as one Sint8x4: extrude.xy, side, flags.
//! let outset = u.half_width_px + 0.5 * u.aa_px;   // cover the antialiasing ramp too
//! let tile_pos = vec2<f32>(v.pos) + vec2<f32>(v.extrude_side_flags.xy) / 63.0 * outset * u.tile_units_per_px;
//! out.position = u.tile_matrix * vec4<f32>(tile_pos, 0.0, 1.0);
//! out.side = f32(v.extrude_side_flags.z);
//! out.dist = v.dist;
//!
//! // Fragment stage.
//! let d = abs(in.side) * outset;                   // distance from the centreline, px
//! let alpha = clamp((outset - d) / u.aa_px, 0.0, 1.0);
//! ```
//!
//! Every edge on the outline of the geometry has `|side| = 1` at both ends, so the ramp always lands on the
//! outline. The ends of butt and square caps are not antialiased this way; MSAA covers them where available.
//!
//! `dist` is the distance along the line from its start in tile units (divide by the width in tile units for a
//! dash pattern in widths). It never decreases along a line; join and cap vertices carry the distance of their
//! joint. On a closed ring the join at the first point carries the ring's full length.
//!
//! `flags` marks vertices of joins ([`LineVertex::FLAG_JOIN`]), caps ([`LineVertex::FLAG_CAP`]) and round fans
//! ([`LineVertex::FLAG_ROUND`]); plain segment vertices have none.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod clip;
mod error;
mod fill;
mod line;
pub mod vertex;

pub use error::GeometryError;
pub use fill::{FillBuffers, FillTessellator, MAX_POLYGON_VERTICES, ring_area2};
pub use line::{
    EXTRUDE_SCALE, LineBuffers, LineCap, LineJoin, LineStyle, LineTessellator, LineVertex, MAX_MITER_LIMIT,
};
