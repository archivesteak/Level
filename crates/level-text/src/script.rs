//! Script itemisation: splitting text into runs of one writing system, so each run is shaped with the right shaper
//! (Arabic joining, Indic reordering, Latin kerning…).
//!
//! The table below maps Unicode blocks to scripts. A block is a close approximation of the Unicode `Script`
//! property for letters, which is all itemisation needs: characters outside every block, and non-letters inside a
//! block (digits, punctuation, spaces), count as *common* and join the surrounding run, and combining marks count as
//! *inherited* and always stay with their base.

use harfrust::Script;

/// The script class of one character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScriptClass {
    /// Digits, punctuation, spaces, symbols: joins the surrounding run.
    Common,
    /// Combining marks and joiners: stays with the preceding character.
    Inherited,
    /// A letter of this script.
    Script(Script),
}

/// What a table range means.
#[derive(Clone, Copy)]
enum Kind {
    Inherited,
    Script(Script),
}

use harfrust::script as s;

/// Sorted, non-overlapping inclusive code point ranges.
const TABLE: &[(u32, u32, Kind)] = &[
    (0x0000, 0x02AF, Kind::Script(s::LATIN)),
    (0x0300, 0x036F, Kind::Inherited),
    (0x0370, 0x03FF, Kind::Script(s::GREEK)),
    (0x0400, 0x052F, Kind::Script(s::CYRILLIC)),
    (0x0530, 0x058F, Kind::Script(s::ARMENIAN)),
    (0x0590, 0x05FF, Kind::Script(s::HEBREW)),
    (0x0600, 0x06FF, Kind::Script(s::ARABIC)),
    (0x0700, 0x074F, Kind::Script(s::SYRIAC)),
    (0x0750, 0x077F, Kind::Script(s::ARABIC)),
    (0x0780, 0x07BF, Kind::Script(s::THAANA)),
    (0x07C0, 0x07FF, Kind::Script(s::NKO)),
    (0x0870, 0x08FF, Kind::Script(s::ARABIC)),
    (0x0900, 0x097F, Kind::Script(s::DEVANAGARI)),
    (0x0980, 0x09FF, Kind::Script(s::BENGALI)),
    (0x0A00, 0x0A7F, Kind::Script(s::GURMUKHI)),
    (0x0A80, 0x0AFF, Kind::Script(s::GUJARATI)),
    (0x0B00, 0x0B7F, Kind::Script(s::ORIYA)),
    (0x0B80, 0x0BFF, Kind::Script(s::TAMIL)),
    (0x0C00, 0x0C7F, Kind::Script(s::TELUGU)),
    (0x0C80, 0x0CFF, Kind::Script(s::KANNADA)),
    (0x0D00, 0x0D7F, Kind::Script(s::MALAYALAM)),
    (0x0D80, 0x0DFF, Kind::Script(s::SINHALA)),
    (0x0E00, 0x0E7F, Kind::Script(s::THAI)),
    (0x0E80, 0x0EFF, Kind::Script(s::LAO)),
    (0x0F00, 0x0FFF, Kind::Script(s::TIBETAN)),
    (0x1000, 0x109F, Kind::Script(s::MYANMAR)),
    (0x10A0, 0x10FF, Kind::Script(s::GEORGIAN)),
    (0x1100, 0x11FF, Kind::Script(s::HANGUL)),
    (0x1200, 0x139F, Kind::Script(s::ETHIOPIC)),
    (0x13A0, 0x13FF, Kind::Script(s::CHEROKEE)),
    (0x1400, 0x167F, Kind::Script(s::CANADIAN_SYLLABICS)),
    (0x1780, 0x17FF, Kind::Script(s::KHMER)),
    (0x1800, 0x18AF, Kind::Script(s::MONGOLIAN)),
    (0x19E0, 0x19FF, Kind::Script(s::KHMER)),
    (0x1AB0, 0x1AFF, Kind::Inherited),
    (0x1C80, 0x1C8F, Kind::Script(s::CYRILLIC)),
    (0x1C90, 0x1CBF, Kind::Script(s::GEORGIAN)),
    (0x1DC0, 0x1DFF, Kind::Inherited),
    (0x1E00, 0x1EFF, Kind::Script(s::LATIN)),
    (0x1F00, 0x1FFF, Kind::Script(s::GREEK)),
    (0x200C, 0x200D, Kind::Inherited),
    (0x20D0, 0x20FF, Kind::Inherited),
    (0x2C60, 0x2C7F, Kind::Script(s::LATIN)),
    (0x2D00, 0x2D2F, Kind::Script(s::GEORGIAN)),
    (0x2DE0, 0x2DFF, Kind::Script(s::CYRILLIC)),
    (0x2E80, 0x2FDF, Kind::Script(s::HAN)),
    (0x3005, 0x3007, Kind::Script(s::HAN)),
    (0x3021, 0x3029, Kind::Script(s::HAN)),
    (0x3038, 0x303B, Kind::Script(s::HAN)),
    (0x3040, 0x309F, Kind::Script(s::HIRAGANA)),
    (0x30A0, 0x30FF, Kind::Script(s::KATAKANA)),
    (0x3100, 0x312F, Kind::Script(s::BOPOMOFO)),
    (0x3130, 0x318F, Kind::Script(s::HANGUL)),
    (0x31A0, 0x31BF, Kind::Script(s::BOPOMOFO)),
    (0x31F0, 0x31FF, Kind::Script(s::KATAKANA)),
    (0x3400, 0x4DBF, Kind::Script(s::HAN)),
    (0x4E00, 0x9FFF, Kind::Script(s::HAN)),
    (0xA640, 0xA69F, Kind::Script(s::CYRILLIC)),
    (0xA720, 0xA7FF, Kind::Script(s::LATIN)),
    (0xA960, 0xA97F, Kind::Script(s::HANGUL)),
    (0xAB30, 0xAB6F, Kind::Script(s::LATIN)),
    (0xAC00, 0xD7FF, Kind::Script(s::HANGUL)),
    (0xF900, 0xFAFF, Kind::Script(s::HAN)),
    (0xFB00, 0xFB06, Kind::Script(s::LATIN)),
    (0xFB13, 0xFB17, Kind::Script(s::ARMENIAN)),
    (0xFB1D, 0xFB4F, Kind::Script(s::HEBREW)),
    (0xFB50, 0xFDFF, Kind::Script(s::ARABIC)),
    (0xFE00, 0xFE0F, Kind::Inherited),
    (0xFE20, 0xFE2F, Kind::Inherited),
    (0xFE70, 0xFEFE, Kind::Script(s::ARABIC)),
    (0xFF21, 0xFF3A, Kind::Script(s::LATIN)),
    (0xFF41, 0xFF5A, Kind::Script(s::LATIN)),
    (0xFF66, 0xFF9F, Kind::Script(s::KATAKANA)),
    (0xFFA0, 0xFFDC, Kind::Script(s::HANGUL)),
    (0x1_B000, 0x1_B16F, Kind::Script(s::HIRAGANA)),
    (0x2_0000, 0x3_FFFF, Kind::Script(s::HAN)),
    (0xE_0100, 0xE_01EF, Kind::Inherited),
];

/// Classifies one character.
pub(crate) fn classify(c: char) -> ScriptClass {
    if c.is_ascii() {
        return if c.is_ascii_alphabetic() { ScriptClass::Script(s::LATIN) } else { ScriptClass::Common };
    }
    let cp = u32::from(c);
    let index = TABLE.partition_point(|&(start, _, _)| start <= cp);
    let Some(&(_, end, kind)) = index.checked_sub(1).and_then(|i| TABLE.get(i)) else {
        return ScriptClass::Common;
    };
    if cp > end {
        return ScriptClass::Common;
    }
    match kind {
        Kind::Inherited => ScriptClass::Inherited,
        Kind::Script(script) if c.is_alphabetic() => ScriptClass::Script(script),
        Kind::Script(_) => ScriptClass::Common,
    }
}

/// Splits `text` into maximal runs of one script. Common and inherited characters join the run they are in; a
/// leading common prefix joins the first script run. Runs of only common characters get `fallback`.
///
/// Calls `run(start, end, script)` with byte ranges in order.
pub(crate) fn itemize(text: &str, fallback: Script, mut run: impl FnMut(usize, usize, Script)) {
    let mut start = 0;
    let mut current: Option<Script> = None;
    for (index, c) in text.char_indices() {
        if let ScriptClass::Script(script) = classify(c) {
            match current {
                None => current = Some(script),
                Some(existing) if existing != script => {
                    run(start, index, existing);
                    start = index;
                    current = Some(script);
                }
                Some(_) => {}
            }
        }
    }
    if start < text.len() {
        run(start, text.len(), current.unwrap_or(fallback));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_and_disjoint() {
        for pair in TABLE.windows(2) {
            assert!(pair[0].0 <= pair[0].1, "{:X}", pair[0].0);
            assert!(pair[0].1 < pair[1].0, "{:X} overlaps {:X}", pair[0].1, pair[1].0);
        }
    }

    #[test]
    fn classifies_letters_marks_and_common() {
        assert_eq!(classify('a'), ScriptClass::Script(s::LATIN));
        assert_eq!(classify('ṭ'), ScriptClass::Script(s::LATIN));
        assert_eq!(classify('ɛ'), ScriptClass::Script(s::LATIN));
        assert_eq!(classify('Ж'), ScriptClass::Script(s::CYRILLIC));
        assert_eq!(classify('Ω'), ScriptClass::Script(s::GREEK));
        assert_eq!(classify('ש'), ScriptClass::Script(s::HEBREW));
        assert_eq!(classify('中'), ScriptClass::Script(s::HAN));
        assert_eq!(classify('\u{0323}'), ScriptClass::Inherited);
        assert_eq!(classify('1'), ScriptClass::Common);
        assert_eq!(classify('—'), ScriptClass::Common);
        assert_eq!(classify('·'), ScriptClass::Common);
        assert_eq!(classify('\u{1F600}'), ScriptClass::Common);
    }

    fn runs(text: &str) -> Vec<(&str, Script)> {
        let mut out = Vec::new();
        itemize(text, s::LATIN, |start, end, script| out.push((&text[start..end], script)));
        out
    }

    #[test]
    fn itemizes_mixed_scripts() {
        assert_eq!(runs(""), vec![]);
        assert_eq!(runs("42"), vec![("42", s::LATIN)]);
        assert_eq!(runs("Main St"), vec![("Main St", s::LATIN)]);
        assert_eq!(runs("12 Москва"), vec![("12 Москва", s::CYRILLIC)]);
        assert_eq!(runs("Delhi दिल्ली 1"), vec![("Delhi ", s::LATIN), ("दिल्ली 1", s::DEVANAGARI)]);
        assert_eq!(runs("Αθήνα / Athens"), vec![("Αθήνα / ", s::GREEK), ("Athens", s::LATIN)]);
    }
}
