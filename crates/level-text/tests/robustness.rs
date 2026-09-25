//! Robustness: arbitrary text, options and corrupted fonts never panic, and results stay well-formed.

mod common;

use std::sync::LazyLock;

use common::{FAMILJEN_REGULAR, Fonts, fonts};
use level_text::{
    Anchor, FontLibrary, GlyphAtlas, GlyphKey, GlyphRasterizer, Justify, PointLayoutOptions, ShapeOptions, Shaper,
    TextTransform,
};
use proptest::prelude::*;

static FONTS: LazyLock<Fonts> = LazyLock::new(fonts);

fn cases() -> u32 {
    std::env::var("PROPTEST_CASES").ok().and_then(|cases| cases.parse().ok()).unwrap_or(512)
}

/// Characters that exercise every code path: scripts with and without fonts, marks, bidi, breaks and controls.
fn interesting_char() -> impl Strategy<Value = char> {
    prop_oneof![
        6 => proptest::char::range('a', 'z'),
        2 => proptest::char::range('A', 'Z'),
        2 => Just(' '),
        1 => prop_oneof![Just('\n'), Just('\r'), Just('\t'), Just('\u{2028}'), Just('\u{0}'), Just('\u{85}')],
        1 => prop_oneof![Just('\u{00A0}'), Just('-'), Just('/'), Just('('), Just(')'), Just('.'), Just('ß')],
        1 => proptest::char::range('\u{0300}', '\u{036F}'),
        1 => proptest::char::range('\u{0391}', '\u{03C9}'),
        1 => proptest::char::range('\u{0410}', '\u{044F}'),
        1 => proptest::char::range('\u{1E00}', '\u{1EFF}'),
        2 => proptest::char::range('\u{05D0}', '\u{05EA}'),
        1 => proptest::char::range('\u{0620}', '\u{064A}'),
        1 => proptest::char::range('\u{0660}', '\u{0669}'),
        1 => proptest::char::range('\u{0900}', '\u{097F}'),
        1 => proptest::char::range('\u{4E00}', '\u{4E80}'),
        1 => prop_oneof![
            Just('\u{200D}'), Just('\u{200C}'), Just('\u{200E}'), Just('\u{200F}'), Just('\u{202A}'),
            Just('\u{202B}'), Just('\u{202C}'), Just('\u{202D}'), Just('\u{202E}'), Just('\u{2066}'),
            Just('\u{2067}'), Just('\u{2068}'), Just('\u{2069}'), Just('\u{FE0F}'), Just('Σ'), Just('İ')
        ],
        1 => Just('\u{1F600}'),
        1 => any::<char>(),
    ]
}

fn text() -> impl Strategy<Value = String> {
    proptest::collection::vec(interesting_char(), 0..48).prop_map(|chars| chars.into_iter().collect())
}

fn transform() -> impl Strategy<Value = TextTransform> {
    prop_oneof![Just(TextTransform::None), Just(TextTransform::Uppercase), Just(TextTransform::Lowercase)]
}

fn length() -> impl Strategy<Value = f32> {
    prop_oneof![8 => -2.0f32..20.0, 1 => Just(f32::NAN), 1 => Just(f32::INFINITY), 1 => Just(0.0)]
}

fn anchor() -> impl Strategy<Value = Anchor> {
    proptest::sample::select(vec![
        Anchor::Center,
        Anchor::Top,
        Anchor::Bottom,
        Anchor::Left,
        Anchor::Right,
        Anchor::TopLeft,
        Anchor::TopRight,
        Anchor::BottomLeft,
        Anchor::BottomRight,
    ])
}

fn justify() -> impl Strategy<Value = Justify> {
    proptest::sample::select(vec![Justify::Left, Justify::Center, Justify::Right, Justify::Auto])
}

fn point_options() -> impl Strategy<Value = PointLayoutOptions> {
    (proptest::option::of(length()), 0.5f32..2.0, -0.2f32..0.5, justify(), anchor(), -3.0f32..3.0, transform())
        .prop_map(|(max_width_em, line_height_em, letter_spacing_em, justify, anchor, offset, transform)| {
            PointLayoutOptions {
                max_width_em,
                line_height_em,
                letter_spacing_em,
                justify,
                anchor,
                offset_em: [offset, -offset],
                transform,
            }
        })
}

proptest! {
    // 512 cases by default; set PROPTEST_CASES for a longer fuzzing run.
    #![proptest_config(ProptestConfig::with_cases(cases()))]

    #[test]
    fn shaping_arbitrary_text(text in text(), transform in transform(), spacing in -0.2f32..0.5, stack_kind in 0usize..4) {
        let fonts = &*FONTS;
        let stacks = [vec![fonts.familjen_medium, fonts.noto_medium], vec![fonts.noto_regular], vec![fonts.familjen_regular], vec![]];
        let stack = &stacks[stack_kind];
        let mut shaper = Shaper::new();
        let options = ShapeOptions { transform, letter_spacing_em: spacing };
        let run = shaper.shape(&fonts.library, &text, stack, &options);

        let mut sum = 0.0;
        for glyph in run.glyphs() {
            prop_assert!(text.is_char_boundary(glyph.cluster as usize) && (glyph.cluster as usize) < text.len());
            prop_assert!(stack.contains(&glyph.font));
            prop_assert!(glyph.advance_em.is_finite() && glyph.x_offset_em.is_finite() && glyph.y_offset_em.is_finite());
            sum += glyph.advance_em;
        }
        prop_assert!((sum - run.advance_em()).abs() < 1e-3);
        prop_assert!(run.missing() <= text.chars().count() * 3);
        // Runs partition the glyphs in order.
        let mut next = 0;
        for text_run in run.runs() {
            prop_assert_eq!(text_run.glyphs.start, next);
            prop_assert!(text_run.glyphs.end > text_run.glyphs.start);
            prop_assert!(run.glyphs()[text_run.glyphs.clone()].iter().all(|glyph| glyph.font == text_run.font));
            next = text_run.glyphs.end;
        }
        prop_assert_eq!(next, run.glyphs().len());
        // A second shaper gives the same result.
        prop_assert_eq!(&run, &Shaper::new().shape(&fonts.library, &text, stack, &options));
    }

    #[test]
    fn point_layout_of_arbitrary_text(text in text(), options in point_options()) {
        let fonts = &*FONTS;
        let mut shaper = Shaper::new();
        let layout = shaper.layout_point(&fonts.library, &text, &fonts.stack(), &options);
        prop_assert!(layout.bounds_em.iter().all(|value| value.is_finite()));
        prop_assert!(layout.width_em() >= 0.0 && layout.height_em() >= 0.0);
        prop_assert!(layout.line_count <= text.chars().count());
        for glyph in &layout.glyphs {
            prop_assert!(glyph.x_em.is_finite() && glyph.y_em.is_finite());
            prop_assert!(glyph.glyph != 0);
            // Every glyph's origin is within the box, give or take a few ems of overhang and negative spacing.
            prop_assert!(glyph.y_em >= layout.bounds_em[1] - 1.0 && glyph.y_em <= layout.bounds_em[3] + 1.0);
        }
        if layout.line_count == 0 {
            prop_assert!(layout.glyphs.is_empty());
        }
    }

    #[test]
    fn line_labels_of_arbitrary_text(text in text(), transform in transform(), spacing in 0.0f32..0.5) {
        let fonts = &*FONTS;
        let mut shaper = Shaper::new();
        let options = ShapeOptions { transform, letter_spacing_em: spacing };
        let label = shaper.shape_line_label(&fonts.library, &text, &fonts.stack(), &options);
        prop_assert!(label.width_em.is_finite() && label.width_em >= 0.0);
        prop_assert!(label.baseline_offset_em > 0.0);
        let mut previous = f32::NEG_INFINITY;
        for glyph in &label.glyphs {
            prop_assert!(glyph.x_em >= previous - 1e-4, "pen positions only move forward");
            prop_assert!(glyph.x_em <= label.width_em + glyph.advance_em.abs() + spacing + 1e-3);
            previous = glyph.x_em;
        }
    }

    #[test]
    fn corrupted_fonts_never_panic(
        edits in proptest::collection::vec((any::<proptest::sample::Index>(), any::<u8>()), 1..24),
        truncate in proptest::option::of(any::<proptest::sample::Index>()),
        use_noto in any::<bool>(),
        text in text(),
    ) {
        let source: &[u8] = if use_noto {
            include_bytes!("../../../assets/fonts/NotoSans-Regular.ttf")
        } else {
            FAMILJEN_REGULAR
        };
        let mut bytes = source.to_vec();
        for (index, value) in edits {
            let index = index.index(bytes.len());
            bytes[index] = value;
        }
        if let Some(cut) = truncate {
            bytes.truncate(cut.index(bytes.len()));
        }
        let mut library = FontLibrary::new();
        let Ok(font) = library.add(bytes) else { return Ok(()) };
        let fallback = library.add_static(FAMILJEN_REGULAR).unwrap();
        let mut shaper = Shaper::new();
        let stack = [font, fallback];
        let run = shaper.shape(&library, &text, &stack, &ShapeOptions::default());
        let _ = shaper.layout_point(&library, &text, &stack, &PointLayoutOptions::default());
        let _ = shaper.shape_line_label(&library, &text, &stack, &ShapeOptions::default());
        let _ = library.name(font);
        let metrics = library.metrics(font).unwrap();
        prop_assert!(metrics.ascent.is_finite() && metrics.descent.is_finite() && metrics.cap_height > 0.0);

        let mut rasterizer = GlyphRasterizer::new();
        let mut atlas = GlyphAtlas::default();
        let count = library.glyph_count(font).unwrap();
        let glyphs = run.glyphs().iter().filter(|glyph| glyph.font == font).map(|glyph| glyph.glyph);
        for glyph in glyphs.chain((0..count.min(40)).map(|glyph| glyph * 7 % count)) {
            if let Ok(bitmap) = rasterizer.rasterize(&library, font, glyph) {
                prop_assert_eq!(bitmap.data.len(), (bitmap.width * bitmap.height) as usize);
            }
            let _ = atlas.get_or_insert(&library, &mut rasterizer, GlyphKey::new(font, glyph));
        }
    }
}

#[test]
fn pathological_inputs() {
    let fonts = &*FONTS;
    let mut shaper = Shaper::new();
    let stack = fonts.stack();
    let long_word = "a".repeat(100_000);
    let marks = format!("a{}", "\u{0301}".repeat(5_000));
    let controls = "\u{202E}\u{2067}".repeat(200) + "abc אבג";
    let newlines = "\n".repeat(10_000);
    let words = "word ".repeat(20_000);
    for text in [long_word.as_str(), &marks, &controls, &newlines, &words] {
        let run = shaper.shape(&fonts.library, text, &stack, &ShapeOptions::default());
        assert!(run.advance_em().is_finite());
        let layout = shaper.layout_point(&fonts.library, text, &stack, &PointLayoutOptions::default());
        assert!(layout.bounds_em.iter().all(|value| value.is_finite()));
        let label = shaper.shape_line_label(&fonts.library, text, &stack, &ShapeOptions::default());
        assert!(label.width_em.is_finite());
    }
    // 20,000 words at 10 em: thousands of balanced lines.
    let layout = shaper.layout_point(&fonts.library, &words, &stack, &PointLayoutOptions::default());
    assert!(layout.line_count > 1_000);
    assert!(layout.width_em() <= 10.0 + 1e-3);
}
