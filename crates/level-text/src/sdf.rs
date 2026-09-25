//! Glyph signed distance fields.
//!
//! Pipeline: skrifa draws the unhinted outline at [`SDF_PX_PER_EM`]; ab_glyph_rasterizer computes exact area
//! coverage; the coverage is clamped and quantised to 8 bits; the Felzenszwalb distance transform of
//! `sdf_glyph_renderer` (ported to reuse its buffers, byte-for-byte identical) encodes the field as bytes.

use ab_glyph_rasterizer::{Point, Rasterizer, point};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{GlyphId, MetadataProvider};

use crate::distance::DistanceTransform;
use crate::{FontId, FontLibrary, RasterError};

/// Atlas resolution: texels per em.
pub const SDF_PX_PER_EM: f32 = 32.0;
/// Empty texels around each glyph, so the distance field can extend outside the outline.
pub const SDF_BUFFER: u32 = 6;
/// Distance, in texels, covered by the full range of the field.
pub const SDF_RADIUS: u32 = 8;
/// Fraction of the byte range used for distances inside the outline. The edge encodes as
/// `255 × (1 − SDF_CUTOFF)` = [`SDF_EDGE`]; values fall to 0 at `SDF_RADIUS × (1 − SDF_CUTOFF)` = 6 texels outside
/// and reach 255 at `SDF_RADIUS × SDF_CUTOFF` = 2 texels inside.
pub const SDF_CUTOFF: f32 = 0.25;
/// The byte value of the outline itself. A shader recovers the signed distance in texels as
/// `(0.75 − v) × SDF_RADIUS` with `v` the sampled value in 0‥1 (positive outside).
pub const SDF_EDGE: u8 = 191;
/// Largest glyph, in texels at [`SDF_PX_PER_EM`] (8 em), before the buffer is added.
pub const MAX_GLYPH_SIZE: u32 = 256;

/// A glyph's signed distance field: one byte per texel, row by row from the top, at [`SDF_PX_PER_EM`].
///
/// The bitmap includes the [`SDF_BUFFER`]. Its top-left corner sits `bearing_x` texels right of the pen position
/// and `bearing_y` texels above the baseline, so with the pen at `(x, y)` (y down) the bitmap covers
/// `x + bearing_x ‥ x + bearing_x + width` and `y − bearing_y ‥ y − bearing_y + height`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GlyphBitmap {
    /// Width in texels.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
    /// Texels from the pen position to the bitmap's left edge.
    pub bearing_x: i32,
    /// Texels from the baseline up to the bitmap's top edge.
    pub bearing_y: i32,
    /// `width × height` bytes: 0 is far outside, [`SDF_EDGE`] is the outline, 255 is inside.
    pub data: Vec<u8>,
}

impl GlyphBitmap {
    /// The bitmap of a glyph that draws nothing, such as a space.
    pub const fn empty() -> Self {
        Self { width: 0, height: 0, bearing_x: 0, bearing_y: 0, data: Vec::new() }
    }

    /// Whether the glyph draws nothing.
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }
}

/// Renders glyph SDFs. Holds reusable buffers, so each worker thread should own one.
#[derive(Debug)]
pub struct GlyphRasterizer {
    rasterizer: Rasterizer,
    path: Vec<PathElement>,
    alpha: Vec<u8>,
    distance: DistanceTransform,
}

impl Default for GlyphRasterizer {
    fn default() -> Self {
        Self::new()
    }
}

impl GlyphRasterizer {
    /// Creates a rasterizer.
    pub fn new() -> Self {
        Self {
            rasterizer: Rasterizer::new(0, 0),
            path: Vec::new(),
            alpha: Vec::new(),
            distance: DistanceTransform::default(),
        }
    }

    /// Renders the signed distance field of glyph `glyph` of `font`.
    ///
    /// Glyphs without an outline (spaces) give [`GlyphBitmap::empty`]. Overlapping contours (common in variable
    /// and unmerged fonts) are handled: coverage is clamped before the distance transform.
    ///
    /// # Errors
    ///
    /// [`RasterError`] when the font or glyph does not exist, the outline is malformed, or the glyph is larger than
    /// [`MAX_GLYPH_SIZE`].
    pub fn rasterize(&mut self, library: &FontLibrary, font: FontId, glyph: u32) -> Result<GlyphBitmap, RasterError> {
        let font_ref = library.font_ref(font).ok_or(RasterError::UnknownFont(font))?;
        if glyph >= library.glyph_count(font).unwrap_or(0) {
            return Err(RasterError::UnknownGlyph { font, glyph });
        }
        let malformed = RasterError::MalformedOutline { font, glyph };
        let outline = font_ref.outline_glyphs().get(GlyphId::new(glyph)).ok_or_else(|| malformed.clone())?;

        self.path.clear();
        let mut pen = RecordingPen { path: &mut self.path, bounds: Bounds::EMPTY, pending_start: None };
        outline
            .draw(DrawSettings::unhinted(Size::new(SDF_PX_PER_EM), LocationRef::default()), &mut pen)
            .map_err(|_| malformed.clone())?;
        let bounds = pen.bounds;
        if bounds.is_empty() {
            return Ok(GlyphBitmap::empty());
        }
        if ![bounds.min_x, bounds.min_y, bounds.max_x, bounds.max_y].iter().all(|v| v.is_finite()) {
            return Err(malformed);
        }
        let (left, bottom) = (bounds.min_x.floor(), bounds.min_y.floor());
        let (right, top) = (bounds.max_x.ceil(), bounds.max_y.ceil());
        let (glyph_width, glyph_height) = (right - left, top - bottom);
        if glyph_width <= 0.0 || glyph_height <= 0.0 {
            return Ok(GlyphBitmap::empty());
        }
        let max = MAX_GLYPH_SIZE as f32;
        if glyph_width > max || glyph_height > max {
            return Err(RasterError::GlyphTooLarge { font, glyph });
        }
        // Both are whole numbers in 1..=MAX_GLYPH_SIZE.
        let (glyph_width, glyph_height) = (glyph_width as usize, glyph_height as usize);
        let buffer = SDF_BUFFER as usize;
        let (width, height) = (glyph_width + 2 * buffer, glyph_height + 2 * buffer);

        // Outline coordinates → canvas texels, y down, with the buffer on every side.
        let origin_x = left - SDF_BUFFER as f32;
        let origin_y = top + SDF_BUFFER as f32;
        let to_canvas = |x: f32, y: f32| point(x - origin_x, origin_y - y);
        self.rasterizer.reset(width, height);
        draw_path(&mut self.rasterizer, &self.path, to_canvas);

        let alpha = &mut self.alpha;
        alpha.clear();
        alpha.resize(width * height, 0);
        self.rasterizer.for_each_pixel(|index, coverage| {
            // Overlapping contours add up past 1, and empty texels carry ~1e-7 of accumulated rounding noise:
            // clamp, then quantise so the noise vanishes before the distance transform.
            // Coverage is never negative, so adding one half and truncating rounds to nearest (`f32::round` is a
            // library call on baseline x86-64, and this runs for every texel).
            if let Some(texel) = alpha.get_mut(index) {
                *texel = (coverage.min(1.0) * 255.0 + 0.5) as u8;
            }
        });
        let mut data = Vec::with_capacity(width * height);
        self.distance.encode(alpha, width, height, f64::from(SDF_RADIUS), f64::from(SDF_CUTOFF), &mut data);
        Ok(GlyphBitmap {
            width: width as u32,
            height: height as u32,
            bearing_x: origin_x as i32,
            bearing_y: origin_y as i32,
            data,
        })
    }

    /// Unclamped area coverage of the glyph on the canvas of the last [`rasterize`](Self::rasterize) call, which
    /// must have returned `bitmap`. Values above 1 mark overlapping contours.
    #[cfg(test)]
    fn raw_coverage(&mut self, bitmap: &GlyphBitmap) -> Vec<f32> {
        let (origin_x, origin_y) = (bitmap.bearing_x as f32, bitmap.bearing_y as f32);
        self.rasterizer.reset(bitmap.width as usize, bitmap.height as usize);
        draw_path(&mut self.rasterizer, &self.path, |x, y| point(x - origin_x, origin_y - y));
        let mut coverage = vec![0.0; bitmap.data.len()];
        self.rasterizer.for_each_pixel(|index, value| coverage[index] = value);
        coverage
    }
}

/// A recorded outline command, in pixels at [`SDF_PX_PER_EM`], y up.
#[derive(Clone, Copy, Debug)]
enum PathElement {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    QuadTo(f32, f32, f32, f32),
    CurveTo(f32, f32, f32, f32, f32, f32),
    Close,
}

/// Bounding box of every point of an outline, control points included, so it always contains the outline even
/// when the font's own bounding boxes are wrong.
#[derive(Clone, Copy, Debug)]
struct Bounds {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
}

impl Bounds {
    const EMPTY: Self =
        Self { min_x: f32::INFINITY, min_y: f32::INFINITY, max_x: f32::NEG_INFINITY, max_y: f32::NEG_INFINITY };

    fn add(&mut self, x: f32, y: f32) {
        self.min_x = self.min_x.min(x);
        self.min_y = self.min_y.min(y);
        self.max_x = self.max_x.max(x);
        self.max_y = self.max_y.max(y);
    }

    fn is_empty(&self) -> bool {
        !(self.min_x <= self.max_x && self.min_y <= self.max_y)
    }
}

/// Records outline commands and their bounds, so the canvas can be sized before anything is drawn.
///
/// A contour's start point counts towards the bounds once the contour draws something; a lone move does not.
struct RecordingPen<'a> {
    path: &'a mut Vec<PathElement>,
    bounds: Bounds,
    pending_start: Option<(f32, f32)>,
}

impl RecordingPen<'_> {
    fn draw(&mut self, element: PathElement, points: &[(f32, f32)]) {
        if let Some((x, y)) = self.pending_start.take() {
            self.bounds.add(x, y);
        }
        for &(x, y) in points {
            self.bounds.add(x, y);
        }
        self.path.push(element);
    }
}

impl OutlinePen for RecordingPen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.pending_start = Some((x, y));
        self.path.push(PathElement::MoveTo(x, y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.draw(PathElement::LineTo(x, y), &[(x, y)]);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.draw(PathElement::QuadTo(cx0, cy0, x, y), &[(cx0, cy0), (x, y)]);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.draw(PathElement::CurveTo(cx0, cy0, cx1, cy1, x, y), &[(cx0, cy0), (cx1, cy1), (x, y)]);
    }

    fn close(&mut self) {
        self.path.push(PathElement::Close);
    }
}

/// Replays a recorded path into the rasterizer, closing every open contour. Every point that is drawn lies within
/// the recorded bounds, hence inside the canvas.
fn draw_path(rasterizer: &mut Rasterizer, path: &[PathElement], to_canvas: impl Fn(f32, f32) -> Point) {
    let origin = point(0.0, 0.0);
    let (mut start, mut last) = (origin, origin);
    let mut open = false;
    for &element in path {
        match element {
            PathElement::MoveTo(x, y) => {
                if open && last != start {
                    rasterizer.draw_line(last, start);
                }
                start = to_canvas(x, y);
                last = start;
                open = true;
            }
            PathElement::LineTo(x, y) => {
                let p = to_canvas(x, y);
                rasterizer.draw_line(last, p);
                last = p;
            }
            PathElement::QuadTo(cx, cy, x, y) => {
                let p = to_canvas(x, y);
                rasterizer.draw_quad(last, to_canvas(cx, cy), p);
                last = p;
            }
            PathElement::CurveTo(cx0, cy0, cx1, cy1, x, y) => {
                let p = to_canvas(x, y);
                rasterizer.draw_cubic(last, to_canvas(cx0, cy0), to_canvas(cx1, cy1), p);
                last = p;
            }
            PathElement::Close => {
                if last != start {
                    rasterizer.draw_line(last, start);
                }
                last = start;
                open = false;
            }
        }
    }
    if open && last != start {
        rasterizer.draw_line(last, start);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAMILJEN_MEDIUM: &[u8] = include_bytes!("../../../fixtures/fonts/FamiljenGrotesk-Medium.ttf");
    const FAMILJEN_REGULAR: &[u8] = include_bytes!("../../../fixtures/fonts/FamiljenGrotesk-Regular.ttf");

    fn library() -> (FontLibrary, [FontId; 2]) {
        let mut library = FontLibrary::new();
        let medium = library.add_static(FAMILJEN_MEDIUM).unwrap();
        let regular = library.add_static(FAMILJEN_REGULAR).unwrap();
        (library, [medium, regular])
    }

    #[test]
    fn overlapping_contours_leave_no_seams() {
        let (library, fonts) = library();
        let mut rasterizer = GlyphRasterizer::new();
        for font in fonts {
            for ch in ['A', 'Q', '4'] {
                let glyph = library.glyph_for_char(font, ch).unwrap();
                let bitmap = rasterizer.rasterize(&library, font, glyph).unwrap();
                let coverage = rasterizer.raw_coverage(&bitmap);
                // The contours really overlap: the unclamped coverage exceeds 1 where they do.
                let overlap = coverage.iter().filter(|&&value| value > 1.05).count();
                assert!(overlap > 0, "{ch}: no overlapping contours");

                // A fully covered texel's centre is at least half a texel inside the outline, so its value must be
                // above the edge: no seam where the contours overlap, and no hole anywhere inside.
                let mut inside = 0;
                for (&value, &covered) in bitmap.data.iter().zip(&coverage) {
                    if covered >= 1.0 - 1e-3 {
                        inside += 1;
                        assert!(value > SDF_EDGE, "{ch}: seam: covered texel at {value}");
                    }
                }
                assert!(inside > 30, "{ch}: only {inside} covered texels");
            }
        }
    }

    #[test]
    fn distance_field_has_no_nan() {
        let (library, [font, _]) = library();
        let mut rasterizer = GlyphRasterizer::new();
        for ch in ['A', 'Q', '4', 'g', '@', '.', 'W'] {
            let glyph = library.glyph_for_char(font, ch).unwrap();
            let bitmap = rasterizer.rasterize(&library, font, glyph).unwrap();
            // Recompute the floating-point field the bytes were made from.
            let alpha =
                rasterizer.raw_coverage(&bitmap).iter().map(|&value| (value.min(1.0) * 255.0).round() as u8).collect();
            let buffer = SDF_BUFFER as usize;
            let field = sdf_glyph_renderer::BitmapGlyph::new(
                alpha,
                bitmap.width as usize - 2 * buffer,
                bitmap.height as usize - 2 * buffer,
                buffer,
            )
            .unwrap()
            .render_sdf(SDF_RADIUS as usize);
            assert!(field.iter().all(|value| value.is_finite() && (-1.0..=1.0).contains(value)), "{ch}");
            // The reference implementation gives exactly the same bytes.
            assert_eq!(sdf_glyph_renderer::clamp_to_u8(&field, f64::from(SDF_CUTOFF)).unwrap(), bitmap.data, "{ch}");
        }
    }

    #[test]
    fn distance_transform_matches_sdf_glyph_renderer_for_every_glyph() {
        let mut library = FontLibrary::new();
        for data in [
            FAMILJEN_MEDIUM,
            FAMILJEN_REGULAR,
            include_bytes!("../../../assets/fonts/NotoSans-Regular.ttf"),
            include_bytes!("../../../assets/fonts/NotoSans-Bold.ttf"),
        ] {
            library.add_static(data).unwrap();
        }
        let mut rasterizer = GlyphRasterizer::new();
        let buffer = SDF_BUFFER as usize;
        let mut compared = 0;
        for (font, _) in library.iter() {
            for glyph in 0..library.glyph_count(font).unwrap() {
                let bitmap = rasterizer.rasterize(&library, font, glyph).unwrap();
                if bitmap.is_empty() {
                    continue;
                }
                let reference = sdf_glyph_renderer::BitmapGlyph::new(
                    rasterizer.alpha.clone(),
                    bitmap.width as usize - 2 * buffer,
                    bitmap.height as usize - 2 * buffer,
                    buffer,
                )
                .unwrap()
                .render_sdf(SDF_RADIUS as usize);
                let reference = sdf_glyph_renderer::clamp_to_u8(&reference, f64::from(SDF_CUTOFF)).unwrap();
                assert!(reference == bitmap.data, "{font} glyph {glyph} differs from sdf_glyph_renderer");
                compared += 1;
            }
        }
        assert!(compared > 5000, "{compared}");
    }

    #[test]
    fn empty_texels_stay_empty() {
        let (library, [font, _]) = library();
        let mut rasterizer = GlyphRasterizer::new();
        let glyph = library.glyph_for_char(font, 'O').unwrap();
        let bitmap = rasterizer.rasterize(&library, font, glyph).unwrap();
        let coverage = rasterizer.raw_coverage(&bitmap);
        // Accumulated rounding leaves values like 1e-7 in texels the outline never touches; quantising makes them
        // exactly empty, so the corners (over 7 texels from the ink) sit at the bottom of the range.
        assert!(coverage.iter().all(|&value| value >= 0.0 && value.is_finite()));
        let (width, height) = (bitmap.width as usize, bitmap.height as usize);
        for (x, y) in [(0, 0), (width - 1, 0), (0, height - 1), (width - 1, height - 1)] {
            assert_eq!(bitmap.data[y * width + x], 0);
        }
        // The counter of the O is empty: its centre is outside the outline.
        assert!(bitmap.data[height / 2 * width + width / 2] < SDF_EDGE);
    }

    #[test]
    fn bounds_include_contour_start_points() {
        let mut path = Vec::new();
        let mut pen = RecordingPen { path: &mut path, bounds: Bounds::EMPTY, pending_start: None };
        pen.move_to(100.0, 100.0); // a lone move draws nothing
        pen.move_to(-3.0, 2.0);
        pen.line_to(5.0, 2.0);
        pen.line_to(5.0, 9.0);
        pen.close();
        let bounds = pen.bounds;
        assert_eq!([bounds.min_x, bounds.min_y, bounds.max_x, bounds.max_y], [-3.0, 2.0, 5.0, 9.0]);
        assert!(Bounds::EMPTY.is_empty());
    }
}
