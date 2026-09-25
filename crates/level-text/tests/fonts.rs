//! Font library: loading, names, metrics, lookup and bad data.

mod common;

use std::sync::Arc;

use common::{FAMILJEN_MEDIUM, FAMILJEN_REGULAR, assert_close, fonts};
use level_text::{FontError, FontId, FontLibrary};

#[cfg(feature = "builtin-fonts")]
#[test]
fn builtin_fonts_load_with_their_names() {
    use level_text::builtin;

    let library = FontLibrary::with_builtin_fonts();
    let names: Vec<_> = library.iter().map(|(_, name)| name).collect();
    assert_eq!(names, ["Noto Sans Regular", "Noto Sans Medium", "Noto Sans Bold"]);
    for name in [builtin::REGULAR, builtin::MEDIUM, builtin::BOLD] {
        let id = library.find(name).unwrap();
        assert_eq!(library.name(id), Some(name));
    }
    assert_eq!(library.len(), 3);
    assert!(!library.is_empty());
}

#[test]
fn familjen_names_use_typographic_family() {
    let mut library = FontLibrary::new();
    let regular = library.add(FAMILJEN_REGULAR.to_vec()).unwrap();
    let medium = library.add(Arc::<[u8]>::from(FAMILJEN_MEDIUM)).unwrap();
    // Medium's legacy family name is "Familjen Grotesk Medium" with style "Regular"; the typographic names win.
    assert_eq!(library.name(regular), Some("Familjen Grotesk Regular"));
    assert_eq!(library.name(medium), Some("Familjen Grotesk Medium"));
}

#[test]
fn familjen_metrics_in_em() {
    let fonts = fonts();
    let metrics = fonts.library.metrics(fonts.familjen_medium).unwrap();
    assert_eq!(metrics.units_per_em, 1200);
    assert_close(metrics.ascent, 1230.0 / 1200.0);
    assert_close(metrics.descent, -270.0 / 1200.0);
    assert_close(metrics.line_gap, 0.0);
    assert_close(metrics.cap_height, 780.0 / 1200.0);
    assert_close(metrics.x_height, 600.0 / 1200.0);
}

#[test]
fn noto_metrics_in_em() {
    let fonts = fonts();
    let metrics = fonts.library.metrics(fonts.noto_medium).unwrap();
    assert_eq!(metrics.units_per_em, 1000);
    assert_close(metrics.ascent, 1.069);
    assert_close(metrics.descent, -0.293);
    assert_close(metrics.cap_height, 0.714);
    assert_close(metrics.x_height, 0.539);
}

#[test]
fn find_ignores_case_and_whitespace_and_prefers_latest() {
    let mut library = fonts().library;
    let original = library.find("Noto Sans Medium").unwrap();
    assert_eq!(library.find("  noto sans MEDIUM "), Some(original));
    assert_eq!(library.find("Noto Sans"), None);
    assert_eq!(library.find(""), None);

    // Registering a font under an existing name replaces it for lookups.
    let replacement = library.add_static(common::NOTO[1]).unwrap();
    assert_ne!(replacement, original);
    assert_eq!(library.find("Noto Sans Medium"), Some(replacement));
}

#[test]
fn stack_resolves_names_and_skips_unknown() {
    let fonts = fonts();
    let stack = fonts.library.stack(["Familjen Grotesk Medium", "No Such Font", "Noto Sans Medium"]);
    assert_eq!(stack, [fonts.familjen_medium, fonts.noto_medium]);
}

#[test]
fn glyph_for_char() {
    let fonts = fonts();
    assert!(fonts.library.glyph_for_char(fonts.familjen_medium, 'A').is_some());
    assert_eq!(fonts.library.glyph_for_char(fonts.familjen_medium, 'Ж'), None);
    assert!(fonts.library.glyph_for_char(fonts.noto_medium, 'Ж').is_some());
    assert_eq!(fonts.library.glyph_for_char(fonts.noto_medium, '中'), None);
    assert_eq!(fonts.library.glyph_for_char(FontId::from_index(99).unwrap(), 'A'), None);
}

#[test]
fn builtin_coverage() {
    let fonts = fonts();
    let noto = fonts.noto_regular;
    let covered = |text: &str| text.chars().all(|c| fonts.library.glyph_for_char(noto, c).is_some());
    assert!(covered("AZaz09ÀÿĀſƀɏḀỹ")); // Latin, Latin-1, Extended A/B, Additional
    assert!(covered("ɛɔŋɓɗ")); // IPA letters used in African orthographies
    assert!(covered("ΑΩαωἀῼ")); // Greek and Greek Extended
    assert!(covered("АЯаяЀӿԀԯ")); // Cyrillic and Supplement
    assert!(covered("–—‘’“”…€₽№™ʻ")); // punctuation, currency, letterlike, okina
    assert!(covered("\u{0300}\u{0323}\u{036F}")); // combining marks
    assert!(!covered("中"));
}

#[test]
fn unknown_font_ids_have_no_data() {
    let library = FontLibrary::new();
    let id = FontId::from_index(0).unwrap();
    assert_eq!(library.name(id), None);
    assert_eq!(library.metrics(id), None);
    assert_eq!(library.glyph_count(id), None);
    assert_eq!(library.find("Noto Sans Regular"), None);
}

#[test]
fn garbage_is_rejected() {
    let mut library = FontLibrary::new();
    assert_eq!(library.add(Vec::new()), Err(FontError::Invalid("not a TrueType or OpenType font")));
    assert!(matches!(library.add(vec![0u8; 1000]), Err(FontError::Invalid(_))));
    assert!(matches!(library.add(b"wOFF\0\x01\0\0garbage".to_vec()), Err(FontError::Invalid(_))));
    // A valid sfnt header whose table directory runs past the end of the data.
    assert!(library.add(FAMILJEN_MEDIUM[..64].to_vec()).is_err());
    // A single font has only face 0.
    assert_eq!(library.add_face(FAMILJEN_MEDIUM.to_vec(), 1), Err(FontError::NoSuchFace(1)));
    assert!(library.is_empty());
}

#[test]
fn truncated_fonts_never_panic() {
    let mut library = FontLibrary::new();
    for len in (0..FAMILJEN_REGULAR.len()).step_by(97) {
        let _ = library.add(FAMILJEN_REGULAR[..len].to_vec());
    }
}

#[test]
fn ids_are_dense_and_ordered() {
    let fonts = fonts();
    let ids: Vec<_> = fonts.library.iter().map(|(id, _)| id.index()).collect();
    assert_eq!(ids, [0, 1, 2, 3, 4]);
    assert_eq!(fonts.familjen_medium.index(), 4);
}

#[test]
fn library_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<FontLibrary>();
    let library = Arc::new(fonts().library);
    let names = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..3)
            .map(|index| {
                let library = Arc::clone(&library);
                scope.spawn(move || library.name(FontId::from_index(index).unwrap()).map(str::to_owned))
            })
            .collect();
        handles.into_iter().map(|handle| handle.join().unwrap()).collect::<Vec<_>>()
    });
    assert_eq!(names[2].as_deref(), Some("Noto Sans Bold"));
}
