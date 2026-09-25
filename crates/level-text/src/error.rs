//! Error types.

use crate::FontId;

/// Why a font could not be added to a [`FontLibrary`](crate::FontLibrary).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum FontError {
    /// The bytes are not a TrueType/OpenType font or font collection, or a table the library needs is malformed.
    #[error("invalid font data: {0}")]
    Invalid(&'static str),
    /// The data is a font collection without a face at the requested index.
    #[error("the font collection has no face {0}")]
    NoSuchFace(u32),
    /// The font has no scalable glyph outlines (`glyf`, `CFF` or `CFF2`), so its glyphs cannot be rendered.
    #[error("the font has no scalable glyph outlines")]
    NoOutlines,
    /// The font has no Unicode character map, so no text can be shaped with it.
    #[error("the font has no Unicode character map")]
    NoCharmap,
    /// The library already holds the maximum number of fonts (`u32::MAX`).
    #[error("the font library is full")]
    LibraryFull,
}

/// Why a glyph could not be rasterised.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RasterError {
    /// The font is not in the library.
    #[error("unknown font {0:?}")]
    UnknownFont(FontId),
    /// The font has no glyph with this index.
    #[error("font {font:?} has no glyph {glyph}")]
    UnknownGlyph {
        /// The font.
        font: FontId,
        /// The glyph index.
        glyph: u32,
    },
    /// The glyph's outline data is malformed.
    #[error("glyph {glyph} of font {font:?} has a malformed outline")]
    MalformedOutline {
        /// The font.
        font: FontId,
        /// The glyph index.
        glyph: u32,
    },
    /// The glyph is larger than [`MAX_GLYPH_SIZE`](crate::MAX_GLYPH_SIZE) texels in either direction at the atlas
    /// resolution.
    #[error("glyph {glyph} of font {font:?} is too large for the glyph atlas")]
    GlyphTooLarge {
        /// The font.
        font: FontId,
        /// The glyph index.
        glyph: u32,
    },
}

/// Why a glyph could not be placed in a [`GlyphAtlas`](crate::GlyphAtlas).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AtlasError {
    /// Every page is full, the atlas has reached its page limit, and every glyph that could be evicted is pinned or
    /// was used in the current epoch.
    #[error("the glyph atlas is full")]
    Full,
    /// The bitmap (plus padding) is larger than an atlas page.
    #[error("a {width}×{height} glyph does not fit on an atlas page")]
    GlyphTooLarge {
        /// Bitmap width in texels.
        width: u32,
        /// Bitmap height in texels.
        height: u32,
    },
    /// The bitmap's data length does not match its width and height.
    #[error("glyph bitmap data has {len} bytes, expected {expected}")]
    InvalidBitmap {
        /// Length of the bitmap data.
        len: usize,
        /// `width × height`.
        expected: usize,
    },
}
