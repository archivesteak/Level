//! Shared test fixtures.

#![allow(dead_code)]

use level_text::{FontId, FontLibrary, ShapeOptions, ShapedRun, Shaper, builtin};

/// Familjen Grotesk Regular (1200 units per em, GPOS kerning, ffi ligatures, no Greek or Cyrillic).
pub const FAMILJEN_REGULAR: &[u8] = include_bytes!("../../../../fixtures/fonts/FamiljenGrotesk-Regular.ttf");
/// Familjen Grotesk Medium.
pub const FAMILJEN_MEDIUM: &[u8] = include_bytes!("../../../../fixtures/fonts/FamiljenGrotesk-Medium.ttf");

/// The built-in fonts plus Familjen Grotesk.
pub struct Fonts {
    pub library: FontLibrary,
    pub noto_regular: FontId,
    pub noto_medium: FontId,
    pub noto_bold: FontId,
    pub familjen_regular: FontId,
    pub familjen_medium: FontId,
}

impl Fonts {
    /// Familjen Grotesk Medium with Noto Sans Medium as fallback, as HazardGrid uses them.
    pub fn stack(&self) -> [FontId; 2] {
        [self.familjen_medium, self.noto_medium]
    }
}

/// The Noto Sans subsets, as `FontLibrary::with_builtin_fonts` embeds them (loaded here directly, so the tests also
/// run without the `builtin-fonts` feature).
pub const NOTO: [&[u8]; 3] = [
    include_bytes!("../../../../assets/fonts/NotoSans-Regular.ttf"),
    include_bytes!("../../../../assets/fonts/NotoSans-Medium.ttf"),
    include_bytes!("../../../../assets/fonts/NotoSans-Bold.ttf"),
];

pub fn fonts() -> Fonts {
    let mut library = FontLibrary::new();
    for data in NOTO {
        library.add_static(data).expect("Noto Sans loads");
    }
    let familjen_regular = library.add_static(FAMILJEN_REGULAR).expect("Familjen Grotesk Regular loads");
    let familjen_medium = library.add_static(FAMILJEN_MEDIUM).expect("Familjen Grotesk Medium loads");
    Fonts {
        noto_regular: library.find(builtin::REGULAR).expect("built-in regular"),
        noto_medium: library.find(builtin::MEDIUM).expect("built-in medium"),
        noto_bold: library.find(builtin::BOLD).expect("built-in bold"),
        familjen_regular,
        familjen_medium,
        library,
    }
}

/// Shapes with default options.
pub fn shape(shaper: &mut Shaper, fonts: &Fonts, text: &str, stack: &[FontId]) -> ShapedRun {
    shaper.shape(&fonts.library, text, stack, &ShapeOptions::default())
}

/// Clusters of the shaped glyphs, in display order.
pub fn clusters(run: &ShapedRun) -> Vec<u32> {
    run.glyphs().iter().map(|glyph| glyph.cluster).collect()
}

/// Asserts two lengths in em are equal to within rounding.
#[track_caller]
pub fn assert_close(actual: f32, expected: f32) {
    assert!((actual - expected).abs() < 1e-4, "{actual} != {expected}");
}

/// 300 street-name-like strings (the benchmark set).
pub fn street_names() -> Vec<String> {
    const PREFIXES: [&str; 6] = ["", "North ", "Southeast ", "Northwest ", "East ", "SW "];
    const NAMES: [&str; 20] = [
        "Hawthorne",
        "Belmont",
        "Division",
        "Stark",
        "Burnside",
        "Alberta",
        "Mississippi",
        "Williams",
        "Sandy",
        "Broadway",
        "Martin Luther King Jr",
        "Cesar E Chavez",
        "Foster",
        "Powell",
        "Woodstock",
        "Glisan",
        "Lombard",
        "Killingsworth",
        "Macadam",
        "Vista",
    ];
    const SUFFIXES: [&str; 5] = [" Street", " Avenue", " Boulevard", " Road", " Parkway"];
    (0..300).map(|i| format!("{}{}{}", PREFIXES[i % 6], NAMES[i % 20], SUFFIXES[(i / 7) % 5])).collect()
}
