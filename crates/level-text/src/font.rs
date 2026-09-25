//! Fonts: [`FontLibrary`], [`FontId`] and [`FontMetrics`].

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use skrifa::instance::{LocationRef, Size};
use skrifa::raw::{ReadError, TableProvider};
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider};

use crate::FontError;

/// Identifies a font in a [`FontLibrary`].
///
/// Ids are dense indices in the order fonts were added, and stay valid for the life of the library (fonts are never
/// removed). An id from one library means nothing in another; every function that takes a `FontId` treats an unknown
/// id as a font that has no glyphs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FontId(u32);

impl FontId {
    /// The font's position in its library, starting at 0.
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// The id of the font at position `index` in a library.
    ///
    /// Returns `None` if `index` does not fit in the id (more than `u32::MAX`).
    #[inline]
    pub fn from_index(index: usize) -> Option<Self> {
        u32::try_from(index).ok().map(Self)
    }
}

impl fmt::Display for FontId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "font#{}", self.0)
    }
}

/// Vertical metrics of a font, in em (multiples of the font size).
///
/// Values come from the `OS/2` and `hhea` tables, chosen the way FreeType does. Positive values are above the
/// baseline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontMetrics {
    /// Design units per em.
    pub units_per_em: u16,
    /// Ascender: the top of the line box above the baseline.
    pub ascent: f32,
    /// Descender: the bottom of the line box, negative (below the baseline).
    pub descent: f32,
    /// Extra space the font suggests between lines.
    pub line_gap: f32,
    /// Height of flat capital letters such as H. Measured from the H glyph when the font does not declare it.
    pub cap_height: f32,
    /// Height of flat lowercase letters such as x. Measured from the x glyph when the font does not declare it.
    pub x_height: f32,
}

/// Font bytes, borrowed for the life of the program or shared.
#[derive(Clone)]
enum FontData {
    Static(&'static [u8]),
    Shared(Arc<[u8]>),
}

impl FontData {
    #[inline]
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Static(bytes) => bytes,
            Self::Shared(bytes) => bytes,
        }
    }
}

/// One face in the library.
#[derive(Clone)]
struct FontEntry {
    data: FontData,
    /// Face index in a collection; 0 for a single font.
    face: u32,
    /// Unique across all libraries in the process, so per-font caches (in [`Shaper`](crate::Shaper)) can tell faces
    /// apart even when they are used with several libraries.
    uid: u64,
    name: String,
    metrics: FontMetrics,
    glyph_count: u32,
}

/// Source of [`FontEntry::uid`].
static NEXT_UID: AtomicU64 = AtomicU64::new(1);

/// Names of the built-in fonts, registered by [`FontLibrary::with_builtin_fonts`].
pub mod builtin {
    /// Noto Sans Regular (subset: Latin, Latin Extended, IPA, Greek, Cyrillic, punctuation, currency).
    pub const REGULAR: &str = "Noto Sans Regular";
    /// Noto Sans Medium (same coverage as [`REGULAR`]).
    pub const MEDIUM: &str = "Noto Sans Medium";
    /// Noto Sans Bold (same coverage as [`REGULAR`]).
    pub const BOLD: &str = "Noto Sans Bold";

    /// The font files, in the order Regular, Medium, Bold.
    #[cfg(feature = "builtin-fonts")]
    pub(crate) const DATA: [&[u8]; 3] = [
        include_bytes!("../../../assets/fonts/NotoSans-Regular.ttf"),
        include_bytes!("../../../assets/fonts/NotoSans-Medium.ttf"),
        include_bytes!("../../../assets/fonts/NotoSans-Bold.ttf"),
    ];
}

/// The fonts available for labels.
///
/// A library owns (or shares) the bytes of every font added to it and keeps them alive for its whole life. It is
/// cheap to share between threads behind an `Arc`: every method that shapes or rasterises text takes `&FontLibrary`.
/// Fonts can be added but never removed, so a [`FontId`] stays valid.
///
/// ```
/// # #[cfg(feature = "builtin-fonts")] {
/// use level_text::{FontLibrary, builtin};
///
/// let library = FontLibrary::with_builtin_fonts();
/// let medium = library.find(builtin::MEDIUM).unwrap();
/// assert_eq!(library.name(medium), Some("Noto Sans Medium"));
/// assert_eq!(library.metrics(medium).unwrap().units_per_em, 1000);
/// # }
/// ```
#[derive(Clone, Default)]
pub struct FontLibrary {
    fonts: Vec<FontEntry>,
}

impl FontLibrary {
    /// Creates an empty library.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a library holding the built-in Noto Sans Regular, Medium and Bold fonts.
    ///
    /// They are registered as [`builtin::REGULAR`], [`builtin::MEDIUM`] and [`builtin::BOLD`], with ids 0, 1 and 2.
    #[cfg(feature = "builtin-fonts")]
    pub fn with_builtin_fonts() -> Self {
        let mut library = Self::new();
        for data in builtin::DATA {
            if let Err(error) = library.add_static(data) {
                // Unreachable: the test suite loads every built-in font.
                debug_assert!(false, "built-in font failed to load: {error}");
                log::error!("built-in font failed to load: {error}");
            }
        }
        library
    }

    /// Adds the first face of a font file (TrueType or OpenType, or a collection).
    ///
    /// The library keeps `data` alive; pass an `Arc<[u8]>` to share bytes that are already held elsewhere, or a
    /// `Vec<u8>` / `Box<[u8]>` to hand them over.
    ///
    /// # Errors
    ///
    /// [`FontError`] if the data is not a usable font.
    pub fn add(&mut self, data: impl Into<Arc<[u8]>>) -> Result<FontId, FontError> {
        self.add_face(data, 0)
    }

    /// Adds face `index` of a font file or collection. See [`add`](Self::add).
    ///
    /// # Errors
    ///
    /// [`FontError`] if the data is not a usable font or has no such face.
    pub fn add_face(&mut self, data: impl Into<Arc<[u8]>>, index: u32) -> Result<FontId, FontError> {
        self.push(FontData::Shared(data.into()), index)
    }

    /// Adds the first face of a font whose bytes live for the whole program, such as `include_bytes!` data, without
    /// copying them.
    ///
    /// # Errors
    ///
    /// [`FontError`] if the data is not a usable font.
    pub fn add_static(&mut self, data: &'static [u8]) -> Result<FontId, FontError> {
        self.push(FontData::Static(data), 0)
    }

    fn push(&mut self, data: FontData, face: u32) -> Result<FontId, FontError> {
        let id = FontId::from_index(self.fonts.len()).ok_or(FontError::LibraryFull)?;
        let font = FontRef::from_index(data.bytes(), face).map_err(|error| match error {
            ReadError::InvalidCollectionIndex(index) => FontError::NoSuchFace(index),
            _ => FontError::Invalid("not a TrueType or OpenType font"),
        })?;
        let head = font.head().map_err(|_| FontError::Invalid("missing or malformed head table"))?;
        let upem = head.units_per_em();
        if upem == 0 {
            return Err(FontError::Invalid("units per em is zero"));
        }
        let glyph_count =
            u32::from(font.maxp().map_err(|_| FontError::Invalid("missing or malformed maxp table"))?.num_glyphs());
        if glyph_count == 0 {
            return Err(FontError::Invalid("the font has no glyphs"));
        }
        if !font.charmap().has_map() {
            return Err(FontError::NoCharmap);
        }
        if font.outline_glyphs().format().is_none() {
            return Err(FontError::NoOutlines);
        }
        let metrics = read_metrics(&font, upem);
        let name = read_name(&font, id);
        self.fonts.push(FontEntry {
            data,
            face,
            uid: NEXT_UID.fetch_add(1, Ordering::Relaxed),
            name,
            metrics,
            glyph_count,
        });
        Ok(id)
    }

    /// Finds a font by its full name ("Family Style", as returned by [`name`](Self::name)), ignoring case and
    /// surrounding whitespace.
    ///
    /// When several fonts share a name the most recently added one wins, so an app can replace a built-in font by
    /// registering its own file under the same name.
    pub fn find(&self, name: &str) -> Option<FontId> {
        let name = name.trim();
        let index = self.fonts.iter().rposition(|entry| eq_ignore_case(&entry.name, name))?;
        FontId::from_index(index)
    }

    /// Resolves a list of font names into a font stack, skipping names that are not in the library.
    pub fn stack<'n>(&self, names: impl IntoIterator<Item = &'n str>) -> Vec<FontId> {
        names.into_iter().filter_map(|name| self.find(name)).collect()
    }

    /// The font's full name: "Family Style", built from the typographic family and subfamily names when the font
    /// has them (for example "Noto Sans Medium" or "Familjen Grotesk Regular").
    pub fn name(&self, font: FontId) -> Option<&str> {
        self.entry(font).map(|entry| entry.name.as_str())
    }

    /// The font's vertical metrics.
    pub fn metrics(&self, font: FontId) -> Option<&FontMetrics> {
        self.entry(font).map(|entry| &entry.metrics)
    }

    /// Number of glyphs in the font.
    pub fn glyph_count(&self, font: FontId) -> Option<u32> {
        self.entry(font).map(|entry| entry.glyph_count)
    }

    /// The glyph the font's character map assigns to `ch`, without shaping.
    ///
    /// Useful for pre-warming the glyph atlas; labels should be shaped with a [`Shaper`](crate::Shaper), which
    /// also finds glyphs through composition, decomposition and fallback.
    pub fn glyph_for_char(&self, font: FontId, ch: char) -> Option<u32> {
        let glyph = self.font_ref(font)?.charmap().map(ch)?;
        Some(glyph.to_u32()).filter(|&glyph| glyph != 0)
    }

    /// Number of fonts in the library.
    pub fn len(&self) -> usize {
        self.fonts.len()
    }

    /// Whether the library has no fonts.
    pub fn is_empty(&self) -> bool {
        self.fonts.is_empty()
    }

    /// The ids and names of all fonts, in the order they were added.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (FontId, &str)> + '_ {
        // `push` never lets the length exceed `u32::MAX + 1`, so every index fits.
        self.fonts.iter().enumerate().map(|(index, entry)| (FontId(index as u32), entry.name.as_str()))
    }

    #[inline]
    fn entry(&self, font: FontId) -> Option<&FontEntry> {
        self.fonts.get(font.index())
    }

    /// Parses the font's table directory. Cheap (no table is read), and cannot fail for a font in the library, but
    /// returns an `Option` rather than trusting that.
    #[inline]
    pub(crate) fn font_ref(&self, font: FontId) -> Option<FontRef<'_>> {
        let entry = self.entry(font)?;
        FontRef::from_index(entry.data.bytes(), entry.face).ok()
    }

    /// The font's process-wide unique id and parsed font.
    #[inline]
    pub(crate) fn font_ref_and_uid(&self, font: FontId) -> Option<(FontRef<'_>, u64)> {
        let entry = self.entry(font)?;
        Some((FontRef::from_index(entry.data.bytes(), entry.face).ok()?, entry.uid))
    }
}

impl fmt::Debug for FontLibrary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.fonts.iter().map(|entry| &entry.name)).finish()
    }
}

/// Unicode-aware case-insensitive comparison, without allocating.
fn eq_ignore_case(a: &str, b: &str) -> bool {
    a.chars().flat_map(char::to_lowercase).eq(b.chars().flat_map(char::to_lowercase))
}

fn read_metrics(font: &FontRef<'_>, upem: u16) -> FontMetrics {
    let scale = 1.0 / f32::from(upem);
    let metrics = font.metrics(Size::unscaled(), LocationRef::default());
    let mut ascent = metrics.ascent * scale;
    let mut descent = metrics.descent * scale;
    if !(ascent.is_finite() && descent.is_finite()) || ascent - descent <= 0.0 {
        // Broken vertical metrics: fall back to typical proportions.
        ascent = 0.8;
        descent = -0.2;
    }
    let line_gap = Some(metrics.leading * scale).filter(|gap| gap.is_finite() && *gap >= 0.0).unwrap_or(0.0);
    let glyph_top = |ch: char| {
        let glyph = font.charmap().map(ch)?;
        let bounds = font.glyph_metrics(Size::unscaled(), LocationRef::default()).bounds(glyph)?;
        Some(bounds.y_max * scale)
    };
    let valid = |value: f32| value.is_finite() && value > 0.0;
    let cap_height = metrics
        .cap_height
        .map(|value| value * scale)
        .filter(|&value| valid(value))
        .or_else(|| glyph_top('H').filter(|&value| valid(value)))
        .unwrap_or(0.7);
    let x_height = metrics
        .x_height
        .map(|value| value * scale)
        .filter(|&value| valid(value))
        .or_else(|| glyph_top('x').filter(|&value| valid(value)))
        .unwrap_or(0.5);
    FontMetrics { units_per_em: upem, ascent, descent, line_gap, cap_height, x_height }
}

fn read_name(font: &FontRef<'_>, id: FontId) -> String {
    let get = |name_id: StringId| -> Option<String> {
        let string = font.localized_strings(name_id).english_or_first()?;
        let string: String = string.chars().collect();
        let trimmed = string.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    };
    let join = |family: String, style: String| format!("{family} {style}");
    get(StringId::TYPOGRAPHIC_FAMILY_NAME)
        .zip(get(StringId::TYPOGRAPHIC_SUBFAMILY_NAME))
        .or_else(|| get(StringId::FAMILY_NAME).zip(get(StringId::SUBFAMILY_NAME)))
        .map(|(family, style)| join(family, style))
        .or_else(|| get(StringId::FULL_NAME))
        .or_else(|| get(StringId::POSTSCRIPT_NAME))
        .unwrap_or_else(|| format!("Unnamed font {}", id.index()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_insensitive_names() {
        assert!(eq_ignore_case("Noto Sans Medium", "noto sans MEDIUM"));
        assert!(eq_ignore_case("Αθήνα", "αθήνα"));
        assert!(!eq_ignore_case("Noto Sans", "Noto Sans Medium"));
    }

    #[test]
    fn font_id_index_round_trip() {
        let id = FontId::from_index(7).unwrap();
        assert_eq!(id.index(), 7);
        assert_eq!(id.to_string(), "font#7");
    }
}
