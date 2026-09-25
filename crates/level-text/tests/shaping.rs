//! Shaping: kerning, ligatures, fallback, decomposition, missing glyphs, transforms, spacing and bidi.

mod common;

use common::{assert_close, clusters, fonts, shape};
use level_text::{Direction, FontId, ShapeOptions, ShapedRun, Shaper, TextTransform};

#[test]
fn gpos_kerning_tightens_av() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let stack = [fonts.familjen_medium];
    let av = shape(&mut shaper, &fonts, "AV", &stack);
    let a = shape(&mut shaper, &fonts, "A", &stack);
    let v = shape(&mut shaper, &fonts, "V", &stack);
    assert_eq!(av.glyphs().len(), 2);
    // Familjen kerns only through GPOS: the A's advance drops from 735 to 685 units (1200 per em).
    assert_close(a.glyphs()[0].advance_em, 735.0 / 1200.0);
    assert_close(av.glyphs()[0].advance_em, 685.0 / 1200.0);
    assert!(av.advance_em() < a.advance_em() + v.advance_em());
}

#[test]
fn ffi_ligature() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let run = shape(&mut shaper, &fonts, "office", &[fonts.familjen_medium]);
    // o, f_f_i, c, e — the ligature's cluster starts at the first f and the next glyph is the c.
    assert_eq!(clusters(&run), [0, 1, 4, 5]);
    assert_eq!(run.missing(), 0);
}

#[test]
fn letter_spacing_turns_ligatures_off() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let options = ShapeOptions { letter_spacing_em: 0.1, ..Default::default() };
    let spaced = shaper.shape(&fonts.library, "office", &[fonts.familjen_medium], &options);
    assert_eq!(clusters(&spaced), [0, 1, 2, 3, 4, 5]);
}

#[test]
fn greek_and_cyrillic_fall_back_to_noto() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    for word in ["Αθήνα", "Москва", "Київ"] {
        let run = shape(&mut shaper, &fonts, word, &fonts.stack());
        assert_eq!(run.missing(), 0, "{word}");
        assert_eq!(run.glyphs().len(), word.chars().count(), "{word}");
        assert!(run.glyphs().iter().all(|glyph| glyph.font == fonts.noto_medium && glyph.glyph != 0), "{word}");
        assert_eq!(run.runs().len(), 1);
    }
}

#[test]
fn fallback_is_spliced_per_cluster() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let text = "Café Москва 5";
    let run = shape(&mut shaper, &fonts, text, &fonts.stack());
    assert_eq!(run.missing(), 0);
    let fonts_by_cluster: Vec<_> = run.glyphs().iter().map(|glyph| (glyph.cluster, glyph.font)).collect();
    for (cluster, font) in fonts_by_cluster {
        let c = text[cluster as usize..].chars().next().unwrap();
        let cyrillic = ('\u{0400}'..='\u{04FF}').contains(&c);
        assert_eq!(font == fonts.noto_medium, cyrillic, "{c:?}");
    }
    // Familjen "Café ", Noto "Москва", Familjen " 5".
    let runs: Vec<_> = run.runs().iter().map(|run| (run.font, run.glyphs.len())).collect();
    assert_eq!(runs, [(fonts.familjen_medium, 5), (fonts.noto_medium, 6), (fonts.familjen_medium, 2)]);
    // Clusters stay in logical order across the splice.
    assert!(clusters(&run).windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn fallback_runs_across_the_whole_stack() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    // The first font is missing both scripts, the second only Cyrillic.
    let stack = [fonts.familjen_medium, fonts.familjen_regular, fonts.noto_bold];
    let run = shape(&mut shaper, &fonts, "Ab Жж", &stack);
    assert_eq!(run.missing(), 0);
    let used: Vec<_> = run.glyphs().iter().map(|glyph| glyph.font).collect();
    assert_eq!(used, [fonts.familjen_medium; 3].into_iter().chain([fonts.noto_bold; 2]).collect::<Vec<_>>());
}

#[test]
fn decomposed_marks_stay_in_the_first_font() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    // Familjen has no precomposed ṭ, ḥ or ǎ, but has the base letters and the combining marks: the shaper
    // decomposes them, so they must not fall back to Noto.
    for text in ["ṭ", "ḥ", "ǎ", "Rāmāyaṇa"] {
        let run = shape(&mut shaper, &fonts, text, &fonts.stack());
        assert_eq!(run.missing(), 0, "{text}");
        assert!(run.glyphs().iter().all(|glyph| glyph.font == fonts.familjen_medium), "{text}");
    }
    let run = shape(&mut shaper, &fonts, "ṭ", &fonts.stack());
    assert_eq!(run.glyphs().len(), 2, "base + mark");
    let (base, mark) = (run.glyphs()[0], run.glyphs()[1]);
    assert_eq!((base.cluster, mark.cluster), (0, 0));
    assert_eq!(mark.advance_em, 0.0);
    // The dot sits under the t: positioned by GPOS mark attachment, below the baseline (y down).
    assert!(mark.y_offset_em >= 0.0);
    assert!(mark.x_offset_em < 0.0);
}

#[test]
fn cjk_reports_missing_glyphs() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let run = shape(&mut shaper, &fonts, "東京 Tower", &fonts.stack());
    assert_eq!(run.missing(), 2);
    let missing: Vec<_> = run.glyphs().iter().filter(|glyph| glyph.glyph == 0).collect();
    assert_eq!(missing.len(), 2);
    // Missing clusters end up with the last font of the stack.
    assert!(missing.iter().all(|glyph| glyph.font == fonts.noto_medium));
    // The Latin part is unaffected.
    assert!(run.glyphs().iter().filter(|glyph| glyph.cluster >= 6).all(|glyph| glyph.font == fonts.familjen_medium));
}

#[test]
fn uppercase_is_unicode_aware_and_clusters_point_into_the_input() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let options = ShapeOptions { transform: TextTransform::Uppercase, ..Default::default() };
    let upper = shaper.shape(&fonts.library, "Straße", &fonts.stack(), &options);
    let direct = shape(&mut shaper, &fonts, "STRASSE", &fonts.stack());
    let glyph_ids = |run: &ShapedRun| run.glyphs().iter().map(|glyph| glyph.glyph).collect::<Vec<_>>();
    assert_eq!(glyph_ids(&upper), glyph_ids(&direct));
    // "ß" (bytes 4–5) became "SS": both glyphs point at it.
    assert_eq!(clusters(&upper), [0, 1, 2, 3, 4, 4, 6]);

    let upper = shaper.shape(&fonts.library, "одеса", &fonts.stack(), &options);
    assert_eq!(glyph_ids(&upper), glyph_ids(&shape(&mut shaper, &fonts, "ОДЕСА", &fonts.stack())));
}

#[test]
fn lowercase_uses_final_sigma() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let options = ShapeOptions { transform: TextTransform::Lowercase, ..Default::default() };
    let lower = shaper.shape(&fonts.library, "ΟΔΟΣ", &fonts.stack(), &options);
    let direct = shape(&mut shaper, &fonts, "οδος", &fonts.stack());
    // Same byte lengths, so even the clusters match.
    assert_eq!(lower.glyphs(), direct.glyphs());
    let lower = shaper.shape(&fonts.library, "MAIN STREET", &[fonts.familjen_medium], &options);
    assert_eq!(lower.glyphs(), shape(&mut shaper, &fonts, "main street", &[fonts.familjen_medium]).glyphs());
}

#[test]
fn letter_spacing_adds_to_every_cluster() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let stack = [fonts.familjen_medium];
    let plain = shape(&mut shaper, &fonts, "Main St", &stack);
    let options = ShapeOptions { letter_spacing_em: 0.05, ..Default::default() };
    let spaced = shaper.shape(&fonts.library, "Main St", &stack, &options);
    assert_eq!(plain.glyphs().len(), spaced.glyphs().len());
    assert_close(spaced.advance_em(), plain.advance_em() + 7.0 * 0.05);
    for (a, b) in plain.glyphs().iter().zip(spaced.glyphs()) {
        assert_close(b.advance_em, a.advance_em + 0.05);
    }
    // Negative spacing tightens.
    let options = ShapeOptions { letter_spacing_em: -0.02, ..Default::default() };
    assert!(shaper.shape(&fonts.library, "Main St", &stack, &options).advance_em() < plain.advance_em());
    // Non-finite spacing is ignored.
    let options = ShapeOptions { letter_spacing_em: f32::NAN, ..Default::default() };
    assert_eq!(shaper.shape(&fonts.library, "Main St", &stack, &options), plain);
}

#[test]
fn letter_spacing_keeps_marks_on_their_base() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let options = ShapeOptions { letter_spacing_em: 0.2, ..Default::default() };
    let run = shaper.shape(&fonts.library, "ṭa", &[fonts.familjen_medium], &options);
    // t + dot share a cluster: only the cluster's last glyph gets the spacing.
    let plain = shape(&mut shaper, &fonts, "ṭa", &[fonts.familjen_medium]);
    assert_close(run.glyphs()[0].advance_em, plain.glyphs()[0].advance_em);
    assert_close(run.glyphs()[1].advance_em, plain.glyphs()[1].advance_em + 0.2);
}

#[test]
fn hebrew_in_latin_is_reordered() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    // No font has Hebrew: the glyphs are missing, but their display order is still right.
    let text = "abc אבג def";
    let run = shape(&mut shaper, &fonts, text, &[fonts.familjen_medium]);
    assert_eq!(clusters(&run), [0, 1, 2, 3, 8, 6, 4, 10, 11, 12, 13]);
    assert_eq!(run.missing(), 3);
    let directions: Vec<_> = run.runs().iter().map(|run| (run.direction, run.glyphs.clone())).collect();
    assert_eq!(
        directions,
        [(Direction::LeftToRight, 0..4), (Direction::RightToLeft, 4..7), (Direction::LeftToRight, 7..11)]
    );
}

#[test]
fn right_to_left_paragraph_is_reordered() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    // The first strong character is Hebrew, so the paragraph reads right to left: "abc" ends up on the left.
    let run = shape(&mut shaper, &fonts, "אבג abc", &[fonts.familjen_medium]);
    assert_eq!(clusters(&run), [7, 8, 9, 6, 4, 2, 0]);
    // Numbers keep their order inside right-to-left text.
    let run = shape(&mut shaper, &fonts, "אב 123", &[fonts.familjen_medium]);
    assert_eq!(clusters(&run), [5, 6, 7, 4, 2, 0]);
}

#[test]
fn right_to_left_fallback_keeps_visual_order() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    // Hebrew with a Cyrillic word inside an RTL paragraph: the Cyrillic run falls back to Noto.
    let text = "אב Жд גד";
    let run = shape(&mut shaper, &fonts, text, &fonts.stack());
    // Visual: ד ג ␠ Ж д ␠ ב א
    assert_eq!(clusters(&run), [12, 10, 9, 5, 7, 4, 2, 0]);
    let cyrillic: Vec<_> = run.glyphs().iter().filter(|g| (5..9).contains(&g.cluster)).map(|g| g.font).collect();
    assert_eq!(cyrillic, [fonts.noto_medium; 2]);
}

#[test]
fn empty_text_and_empty_stack() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let run = shape(&mut shaper, &fonts, "", &fonts.stack());
    assert!(run.is_empty());
    assert_eq!((run.missing(), run.advance_em()), (0, 0.0));

    let run = shape(&mut shaper, &fonts, "Main St", &[]);
    assert!(run.is_empty());
    assert_eq!(run.missing(), 6);

    // Ids from another (bigger) library are skipped.
    let unknown = FontId::from_index(1000).unwrap();
    let run = shape(&mut shaper, &fonts, "Main", &[unknown, fonts.familjen_medium]);
    assert_eq!(run.glyphs().len(), 4);
    assert!(run.glyphs().iter().all(|glyph| glyph.font == fonts.familjen_medium));
}

#[test]
fn control_characters_produce_no_glyphs() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let run = shape(&mut shaper, &fonts, "A\nB\tC\u{0000}", &fonts.stack());
    assert_eq!(clusters(&run), [0, 2, 4]);
    assert_eq!(run.missing(), 0);
    // Default-ignorable characters (joiners, bidi marks, variation selectors) vanish too.
    let run = shape(&mut shaper, &fonts, "A\u{200D}B\u{200E}C\u{FE0F}", &fonts.stack());
    assert_eq!(run.glyphs().len(), 3);
    assert_eq!(run.missing(), 0);
}

#[test]
fn very_long_text() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let text = "Laurelhurst Москва אבג 東 ".repeat(2_000);
    let run = shape(&mut shaper, &fonts, &text, &fonts.stack());
    assert_eq!(run.missing(), 3 * 2_000 + 2_000);
    assert!(run.advance_em() > 10_000.0);
    assert!(run.advance_em().is_finite());
}

#[test]
fn shaping_is_deterministic_and_reuses_state() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let mut out = ShapedRun::new();
    let first = shape(&mut shaper, &fonts, "Αθήνα office אבג", &fonts.stack());
    for text in ["", "東京", "Main St", "Αθήνα office אבג"] {
        shaper.shape_into(&fonts.library, text, &fonts.stack(), &ShapeOptions::default(), &mut out);
    }
    assert_eq!(out, first);
    assert_eq!(Shaper::new().shape(&fonts.library, "Αθήνα office אבג", &fonts.stack(), &Default::default()), first);
}

#[test]
fn shaper_works_across_libraries() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let a = shape(&mut shaper, &fonts, "Main", &[fonts.noto_regular]);
    // A different library with a different font at the same id.
    let mut other = level_text::FontLibrary::new();
    let id = other.add_static(common::FAMILJEN_REGULAR).unwrap();
    assert_eq!(id, fonts.noto_regular);
    let b = shaper.shape(&other, "Main", &[id], &ShapeOptions::default());
    assert_ne!(a.glyphs()[0].advance_em, b.glyphs()[0].advance_em);
    assert_eq!(b, Shaper::new().shape(&other, "Main", &[id], &ShapeOptions::default()));
}

#[test]
fn shaper_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Shaper>();
    assert_send::<level_text::GlyphRasterizer>();
    assert_send::<level_text::GlyphAtlas>();
}
