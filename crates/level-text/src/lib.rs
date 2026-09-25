//! Level text: fonts, shaping, SDF glyphs, atlas allocation, line breaking and label layout.
//!
//! - [`FontLibrary`] holds the fonts, including the built-in Noto Sans subsets, and names them "Family Style".
//! - [`Shaper`] turns text into glyphs with [harfrust](https://docs.rs/harfrust) (kerning, marks, ligatures), falls
//!   back through a font stack cluster by cluster, handles right-to-left text, case transforms and letter spacing,
//!   and lays out point labels (balanced line breaking, anchors, justification) and line labels.
//! - [`GlyphRasterizer`] renders glyph signed distance fields at 32 texels per em.
//! - [`GlyphAtlas`] packs them into R8 texture pages, with LRU eviction, pinning and an upload queue for the GPU
//!   thread.
//! - [`IconAtlas`] holds the icons an app registers, from RGBA images or SVG path data ([`IconBitmap`]), as colour
//!   icons or as SDF icons a style can tint.
//!
//! # Units
//!
//! Text lengths are in **em**, multiples of the font size: a 16 px label multiplies them by 16. Positions use **y
//! pointing down**. Glyph bitmaps and atlas entries are in texels at [`SDF_PX_PER_EM`].
//!
//! # Threads
//!
//! [`FontLibrary`] is immutable while shared (wrap it in an `Arc`). [`Shaper`] and [`GlyphRasterizer`] hold scratch
//! buffers: give each worker thread its own. [`GlyphAtlas`] is shared behind a `Mutex`.
//!
//! # Example
//!
//! ```
//! # #[cfg(feature = "builtin-fonts")] {
//! use level_text::{Anchor, FontLibrary, PointLayoutOptions, Shaper, builtin};
//!
//! let library = FontLibrary::with_builtin_fonts();
//! let stack = [library.find(builtin::MEDIUM).unwrap()];
//! let mut shaper = Shaper::new();
//! let layout = shaper.layout_point(
//!     &library,
//!     "Laurelhurst Park Community Garden",
//!     &stack,
//!     &PointLayoutOptions { max_width_em: Some(14.0), anchor: Anchor::Top, ..Default::default() },
//! );
//! // "Laurelhurst Park" / "Community Garden", not "Laurelhurst Park Community" / "Garden".
//! assert_eq!(layout.line_count, 2);
//! assert!(layout.width_em() < 10.0);
//! assert_eq!(layout.bounds_em[1], 0.0); // anchored at the top edge
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod atlas;
mod distance;
mod error;
mod font;
mod icon;
mod layout;
mod script;
mod sdf;
mod shape;

pub use atlas::{AtlasConfig, AtlasEntry, AtlasUpload, GlyphAtlas, GlyphKey, MAX_PAGE_SIZE, MIN_PAGE_SIZE, PageInfo};
pub use error::{AtlasError, FontError, RasterError};
pub use font::{FontId, FontLibrary, FontMetrics, builtin};
pub use icon::{
    IconAtlas, IconBitmap, IconEntry, IconError, IconId, IconImage, IconKind, IconUpload, VectorIcon, VectorPath,
    VectorStroke,
};
pub use layout::{Anchor, Justify, LineGlyph, LineLabelShape, PointLayoutOptions, PositionedGlyph, TextLayout};
pub use sdf::{
    GlyphBitmap, GlyphRasterizer, MAX_GLYPH_SIZE, SDF_BUFFER, SDF_CUTOFF, SDF_EDGE, SDF_PX_PER_EM, SDF_RADIUS,
};
pub use shape::{Direction, ShapeOptions, ShapedGlyph, ShapedRun, Shaper, TextRun, TextTransform};
