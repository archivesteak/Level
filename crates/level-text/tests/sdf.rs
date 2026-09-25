//! Glyph signed distance fields: shape of the field, edges, metrics, determinism and errors.

mod common;

use common::fonts;
use level_text::{
    FontId, FontLibrary, GlyphBitmap, GlyphRasterizer, MAX_GLYPH_SIZE, RasterError, SDF_BUFFER, SDF_EDGE, SDF_PX_PER_EM,
};
use skrifa::instance::{LocationRef, Size};
use skrifa::{FontRef, MetadataProvider};

fn rasterize(library: &FontLibrary, font: FontId, ch: char) -> GlyphBitmap {
    let glyph = library.glyph_for_char(font, ch).unwrap();
    GlyphRasterizer::new().rasterize(library, font, glyph).unwrap()
}

/// Field value at a texel.
fn at(bitmap: &GlyphBitmap, x: usize, y: usize) -> u8 {
    bitmap.data[y * bitmap.width as usize + x]
}

/// 64-bit FNV-1a of the bitmap's size, bearings and texels.
fn checksum(bitmap: &GlyphBitmap) -> u64 {
    let header = [bitmap.width as i64, bitmap.height as i64, bitmap.bearing_x as i64, bitmap.bearing_y as i64];
    let bytes = header.iter().flat_map(|value| value.to_le_bytes()).chain(bitmap.data.iter().copied());
    bytes.fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3))
}

#[test]
fn inside_is_high_outside_is_low() {
    let fonts = fonts();
    for font in [fonts.familjen_medium, fonts.noto_regular, fonts.noto_bold] {
        for ch in ['A', 'Q', '4', 'g', 'H', '@', 'Ж'] {
            let Some(glyph) = fonts.library.glyph_for_char(font, ch) else { continue };
            let bitmap = GlyphRasterizer::new().rasterize(&fonts.library, font, glyph).unwrap();
            let (width, height) = (bitmap.width as usize, bitmap.height as usize);
            assert_eq!(bitmap.data.len(), width * height);
            // The buffer ring is far outside the outline, and the strokes reach well inside it.
            for x in 0..width {
                assert!(at(&bitmap, x, 0) < 64 && at(&bitmap, x, height - 1) < 64, "{ch}");
            }
            for y in 0..height {
                assert!(at(&bitmap, 0, y) < 64 && at(&bitmap, width - 1, y) < 64, "{ch}");
            }
            let max = *bitmap.data.iter().max().unwrap();
            assert!(max > SDF_EDGE + 24, "{ch}: {max}"); // strokes are at least ~1.5 texels wide
            assert!(bitmap.data.contains(&0), "{ch}");
            // Neighbouring texels are one texel apart, so the field changes by about 255 / 8 per texel; distances
            // measured from partially covered texels are accurate to about half a texel.
            for y in 0..height {
                for x in 1..width {
                    let step = (i32::from(at(&bitmap, x, y)) - i32::from(at(&bitmap, x - 1, y))).abs();
                    assert!(step <= 48, "{ch}: step {step} at ({x}, {y})");
                }
            }
        }
    }
}

#[test]
fn the_edge_encodes_as_191() {
    // The H's left stem is a vertical edge at a known position: sample the field there, halfway up.
    let fonts = fonts();
    for (font, bytes) in [
        (fonts.familjen_medium, common::FAMILJEN_MEDIUM),
        (fonts.noto_regular, include_bytes!("../../../assets/fonts/NotoSans-Regular.ttf").as_slice()),
    ] {
        let bitmap = rasterize(&fonts.library, font, 'H');
        let font_ref = FontRef::new(bytes).unwrap();
        let glyph = font_ref.charmap().map('H').unwrap();
        let bounds = font_ref.glyph_metrics(Size::new(SDF_PX_PER_EM), LocationRef::default()).bounds(glyph).unwrap();
        // Edge position in texel coordinates, and the texel centres around it.
        let edge = bounds.x_min - bitmap.bearing_x as f32;
        let row = bitmap.height as usize / 2;
        let left = (edge - 0.5).floor() as usize;
        let t = edge - 0.5 - left as f32;
        let (a, b) = (f32::from(at(&bitmap, left, row)), f32::from(at(&bitmap, left + 1, row)));
        let value = a + (b - a) * t;
        assert!((value - f32::from(SDF_EDGE)).abs() < 12.0, "edge value {value}");
        assert!(a < f32::from(SDF_EDGE) && b > f32::from(SDF_EDGE) - 16.0);
    }
}

#[test]
fn bitmap_matches_the_glyph_bounds() {
    let fonts = fonts();
    let font_ref = FontRef::new(common::FAMILJEN_MEDIUM).unwrap();
    let metrics = font_ref.glyph_metrics(Size::new(SDF_PX_PER_EM), LocationRef::default());
    let buffer = SDF_BUFFER as i32;
    for ch in "AQ4gHjy@ÅÉ.,".chars() {
        let glyph = font_ref.charmap().map(ch).unwrap();
        let bounds = metrics.bounds(glyph).unwrap();
        let bitmap = GlyphRasterizer::new().rasterize(&fonts.library, fonts.familjen_medium, glyph.to_u32()).unwrap();
        assert_eq!(bitmap.bearing_x, bounds.x_min.floor() as i32 - buffer, "{ch}");
        assert_eq!(bitmap.bearing_y, bounds.y_max.ceil() as i32 + buffer, "{ch}");
        assert_eq!(bitmap.width as i32, (bounds.x_max.ceil() - bounds.x_min.floor()) as i32 + 2 * buffer, "{ch}");
        assert_eq!(bitmap.height as i32, (bounds.y_max.ceil() - bounds.y_min.floor()) as i32 + 2 * buffer, "{ch}");
    }
    // Descenders reach below the baseline: the bitmap's bottom edge is below it.
    let g = rasterize(&fonts.library, fonts.familjen_medium, 'g');
    assert!(g.bearing_y - (g.height as i32) < -buffer);
}

#[test]
fn whitespace_is_empty() {
    let fonts = fonts();
    let mut rasterizer = GlyphRasterizer::new();
    for font in [fonts.familjen_medium, fonts.noto_medium] {
        for ch in [' ', '\u{00A0}', '\u{2009}'] {
            let Some(glyph) = fonts.library.glyph_for_char(font, ch) else { continue };
            let bitmap = rasterizer.rasterize(&fonts.library, font, glyph).unwrap();
            assert!(bitmap.is_empty());
            assert_eq!(bitmap, GlyphBitmap::empty());
        }
    }
}

#[test]
fn golden_checksums() {
    let fonts = fonts();
    // Update these only for an intended change of the SDF pipeline or its parameters.
    let cases = [
        (fonts.familjen_medium, 'A', 0x1838_a9ea_b73f_91a2u64),
        (fonts.familjen_medium, 'Q', 0xbf13_b4b7_0c62_5ccd),
        (fonts.familjen_medium, '4', 0x33cb_65ea_5ad2_bde7),
        (fonts.familjen_medium, 'g', 0x77c0_d9ba_1698_c649),
        (fonts.familjen_regular, '@', 0x2031_3677_dbf3_f1bf),
        (fonts.noto_regular, 'Ж', 0x86de_2b3d_5dc4_57f4),
        (fonts.noto_medium, 'ẞ', 0x0bd7_a8fe_7787_c817),
        (fonts.noto_bold, 'Ω', 0x3269_2262_9fcf_0041),
    ];
    let mut rasterizer = GlyphRasterizer::new();
    let mut failures = Vec::new();
    for (font, ch, expected) in cases {
        let glyph = fonts.library.glyph_for_char(font, ch).unwrap();
        let actual = checksum(&rasterizer.rasterize(&fonts.library, font, glyph).unwrap());
        if actual != expected {
            failures.push(format!("{} {ch:?}: 0x{actual:016x}", fonts.library.name(font).unwrap()));
        }
    }
    assert!(failures.is_empty(), "checksums changed:\n{}", failures.join("\n"));
}

#[test]
fn rasterizing_is_deterministic() {
    let fonts = fonts();
    let mut reused = GlyphRasterizer::new();
    // Different sizes in between must not leave anything behind in the reused buffers.
    let first = rasterize(&fonts.library, fonts.familjen_medium, 'Q');
    for ch in ['W', '.', 'Q', '@'] {
        let glyph = fonts.library.glyph_for_char(fonts.familjen_medium, ch).unwrap();
        let bitmap = reused.rasterize(&fonts.library, fonts.familjen_medium, glyph).unwrap();
        if ch == 'Q' {
            assert_eq!(bitmap, first);
        }
    }
}

#[test]
fn every_glyph_of_every_font_rasterizes() {
    let fonts = fonts();
    let mut rasterizer = GlyphRasterizer::new();
    for (font, name) in fonts.library.iter() {
        let count = fonts.library.glyph_count(font).unwrap();
        let mut drawn = 0;
        for glyph in 0..count {
            let bitmap = rasterizer
                .rasterize(&fonts.library, font, glyph)
                .unwrap_or_else(|error| panic!("{name} glyph {glyph}: {error}"));
            assert_eq!(bitmap.data.len(), (bitmap.width * bitmap.height) as usize);
            assert!(bitmap.width <= MAX_GLYPH_SIZE + 2 * SDF_BUFFER);
            drawn += usize::from(!bitmap.is_empty());
        }
        assert!(drawn > count as usize * 9 / 10, "{name}: {drawn} of {count}");
    }
}

#[test]
fn errors() {
    let fonts = fonts();
    let mut rasterizer = GlyphRasterizer::new();
    let unknown = FontId::from_index(77).unwrap();
    assert_eq!(rasterizer.rasterize(&fonts.library, unknown, 1), Err(RasterError::UnknownFont(unknown)));
    let count = fonts.library.glyph_count(fonts.familjen_medium).unwrap();
    assert_eq!(
        rasterizer.rasterize(&fonts.library, fonts.familjen_medium, count),
        Err(RasterError::UnknownGlyph { font: fonts.familjen_medium, glyph: count })
    );
    assert!(rasterizer.rasterize(&fonts.library, fonts.familjen_medium, u32::MAX).is_err());
    // Glyph 0 (.notdef) is a real glyph: Familjen draws a box, the Noto subsets an empty glyph.
    assert!(!rasterizer.rasterize(&fonts.library, fonts.familjen_medium, 0).unwrap().is_empty());
    assert!(rasterizer.rasterize(&fonts.library, fonts.noto_medium, 0).is_ok());
}
