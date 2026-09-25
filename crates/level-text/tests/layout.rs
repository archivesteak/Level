//! Point-label layout (balanced line breaking, anchors, justification) and line-label metrics.

mod common;

use common::{assert_close, fonts};
use level_text::{
    Anchor, FontId, FontLibrary, Justify, PointLayoutOptions, ShapeOptions, Shaper, TextLayout, TextTransform,
};

/// Width of `text` on one line.
fn line_width(shaper: &mut Shaper, library: &FontLibrary, text: &str, stack: &[FontId]) -> f32 {
    let options = PointLayoutOptions { max_width_em: None, ..Default::default() };
    shaper.layout_point(library, text, stack, &options).width_em()
}

/// The glyphs' x positions, grouped into lines by their baselines.
fn lines(layout: &TextLayout) -> Vec<Vec<f32>> {
    let mut lines: Vec<Vec<f32>> = Vec::new();
    let mut baseline = f32::NAN;
    for glyph in &layout.glyphs {
        if glyph.y_em != baseline {
            lines.push(Vec::new());
            baseline = glyph.y_em;
        }
        lines.last_mut().unwrap().push(glyph.x_em);
    }
    lines
}

#[test]
fn balanced_lines() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let stack = [fonts.noto_medium];
    let text = "Laurelhurst Park Community Garden";
    let width = |text: &str, shaper: &mut Shaper| line_width(shaper, &fonts.library, text, &stack);
    let layout_at = |max: f32, shaper: &mut Shaper| {
        shaper.layout_point(
            &fonts.library,
            text,
            &stack,
            &PointLayoutOptions { max_width_em: Some(max), ..Default::default() },
        )
    };

    // At 14 em greedy filling would give "Laurelhurst Park Community" / "Garden"; balanced breaking gives two
    // lines of similar length.
    assert!(width("Laurelhurst Park Community", &mut shaper) < 14.0);
    let layout = layout_at(14.0, &mut shaper);
    assert_eq!(layout.line_count, 2);
    let widest = width("Laurelhurst Park", &mut shaper).max(width("Community Garden", &mut shaper));
    assert_close(layout.width_em(), widest);
    assert_eq!(lines(&layout).len(), 2);
    assert_eq!(layout.glyphs.len(), text.chars().filter(|c| !c.is_whitespace()).count());

    // At 8 em three lines are needed, and none is wider than 8 em.
    let layout = layout_at(8.0, &mut shaper);
    assert_eq!(layout.line_count, 3);
    assert!(layout.width_em() <= 8.0 + 1e-4);
    assert_close(layout.height_em(), 3.0 * 1.2);
}

#[test]
fn balanced_differs_from_greedy() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let stack = [fonts.noto_regular];
    let text = "Rue de la Grande Armée";
    let full = line_width(&mut shaper, &fonts.library, text, &stack);
    let greedy_first = line_width(&mut shaper, &fonts.library, "Rue de la Grande", &stack);
    // A limit that lets "Rue de la Grande" fit on the first line, leaving "Armée" alone.
    let max = greedy_first + 0.01;
    assert!(full > max);
    let layout = shaper.layout_point(
        &fonts.library,
        text,
        &stack,
        &PointLayoutOptions { max_width_em: Some(max), justify: Justify::Left, ..Default::default() },
    );
    assert_eq!(layout.line_count, 2);
    // Balanced: "Rue de la" / "Grande Armée".
    let expected = line_width(&mut shaper, &fonts.library, "Grande Armée", &stack);
    assert_close(layout.width_em(), expected);
    assert!(layout.width_em() < greedy_first);
}

#[test]
fn balanced_breaking_matches_exhaustive_search() {
    // Try every breaking of a few words. A breaking is allowed when every line fits or is a single word. The
    // layout must use the fewest lines, and among those the smallest sum of squared deviations of the line widths
    // from the one-line width divided by the line count.
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let stack = [fonts.noto_regular];
    let words = ["Southeast", "Martin", "Luther", "King", "Jr", "Boulevard", "and", "Hawthorne"];
    let text = words.join(" ");
    let full = line_width(&mut shaper, &fonts.library, &text, &stack);
    for max in [3.0f32, 4.5, 6.0, 8.0, 11.0, 15.0, 40.0] {
        let layout = shaper.layout_point(
            &fonts.library,
            &text,
            &stack,
            &PointLayoutOptions { max_width_em: Some(max), ..Default::default() },
        );
        let mut best: Option<(usize, f64, f32)> = None;
        for mask in 0u32..1 << (words.len() - 1) {
            let mut breaks = vec![0];
            breaks.extend((1..words.len()).filter(|&index| mask & (1 << (index - 1)) != 0));
            breaks.push(words.len());
            let lines: Vec<&[&str]> = breaks.windows(2).map(|pair| &words[pair[0]..pair[1]]).collect();
            let widths: Vec<f32> =
                lines.iter().map(|line| line_width(&mut shaper, &fonts.library, &line.join(" "), &stack)).collect();
            if !lines.iter().zip(&widths).all(|(line, &width)| line.len() == 1 || width <= max + 1e-4) {
                continue;
            }
            let target = f64::from(full) / lines.len() as f64;
            let cost: f64 = widths.iter().map(|&width| (f64::from(width) - target).powi(2)).sum();
            let widest = widths.iter().copied().fold(0.0, f32::max);
            if best.is_none_or(|(count, best_cost, _)| (lines.len(), cost) < (count, best_cost)) {
                best = Some((lines.len(), cost, widest));
            }
        }
        let (count, _, widest) = best.expect("single words always make a valid breaking");
        assert_eq!(layout.line_count, count, "max {max}");
        assert!((layout.width_em() - widest).abs() < 1e-3, "max {max}: {} vs {widest}", layout.width_em());
    }
}

#[test]
fn a_word_wider_than_the_limit_gets_its_own_line() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let stack = [fonts.noto_regular];
    let layout = shaper.layout_point(
        &fonts.library,
        "Mississippi Ave",
        &stack,
        &PointLayoutOptions { max_width_em: Some(1.0), ..Default::default() },
    );
    assert_eq!(layout.line_count, 2);
    assert_close(layout.width_em(), line_width(&mut shaper, &fonts.library, "Mississippi", &stack));
    // Without break opportunities there is one line, however narrow the limit.
    let layout = shaper.layout_point(
        &fonts.library,
        "Mississippi",
        &stack,
        &PointLayoutOptions { max_width_em: Some(0.0), ..Default::default() },
    );
    assert_eq!(layout.line_count, 1);
}

#[test]
fn line_feeds_force_breaks_and_no_limit_keeps_lines_whole() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let stack = [fonts.noto_regular];
    let options = PointLayoutOptions { max_width_em: None, ..Default::default() };
    let layout = shaper.layout_point(&fonts.library, "Pioneer Courthouse Square\nMAX Station", &stack, &options);
    assert_eq!(layout.line_count, 2);
    let layout = shaper.layout_point(&fonts.library, "One\r\nTwo\n\nFour\u{2028}Five", &stack, &options);
    assert_eq!(layout.line_count, 5, "blank lines between text are kept");
    let layout = shaper.layout_point(&fonts.library, "\n\n  Middle  \n\n", &stack, &options);
    assert_eq!(layout.line_count, 1, "blank lines around the text are dropped");
    assert_close(layout.width_em(), line_width(&mut shaper, &fonts.library, "Middle", &stack));
}

#[test]
fn anchors_place_the_box() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let stack = [fonts.familjen_medium];
    let width = line_width(&mut shaper, &fonts.library, "Belmont", &stack);
    let height = 1.25;
    let cases = [
        (Anchor::Center, [-width / 2.0, -height / 2.0]),
        (Anchor::Top, [-width / 2.0, 0.0]),
        (Anchor::Bottom, [-width / 2.0, -height]),
        (Anchor::Left, [0.0, -height / 2.0]),
        (Anchor::Right, [-width, -height / 2.0]),
        (Anchor::TopLeft, [0.0, 0.0]),
        (Anchor::TopRight, [-width, 0.0]),
        (Anchor::BottomLeft, [0.0, -height]),
        (Anchor::BottomRight, [-width, -height]),
    ];
    for (anchor, [x, y]) in cases {
        let options =
            PointLayoutOptions { anchor, line_height_em: height, offset_em: [0.5, -0.25], ..Default::default() };
        let layout = shaper.layout_point(&fonts.library, "Belmont", &stack, &options);
        let [min_x, min_y, max_x, max_y] = layout.bounds_em;
        assert_close(min_x, x + 0.5);
        assert_close(min_y, y - 0.25);
        assert_close(max_x - min_x, width);
        assert_close(max_y - min_y, height);
        assert_eq!(layout.line_count, 1);
        // The first glyph starts at the box's left edge (plus its own offset, 0 for B).
        assert_close(layout.glyphs[0].x_em, min_x);
    }
}

#[test]
fn baseline_sits_in_the_line_box() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    // Familjen: ascent 1.025, descent −0.225 → content 1.25 em. With a 1.25 em line the baseline is 1.025 below
    // the top.
    let options = PointLayoutOptions { anchor: Anchor::TopLeft, line_height_em: 1.25, ..Default::default() };
    let layout = shaper.layout_point(&fonts.library, "Stark", &[fonts.familjen_medium], &options);
    assert_close(layout.glyphs[0].y_em, 1230.0 / 1200.0);
    // Extra line height is split evenly above and below.
    let options = PointLayoutOptions { line_height_em: 1.45, ..options };
    let layout = shaper.layout_point(&fonts.library, "Stark", &[fonts.familjen_medium], &options);
    assert_close(layout.glyphs[0].y_em, 1230.0 / 1200.0 + 0.1);
}

#[test]
fn justification() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let stack = [fonts.noto_regular];
    let text = "Oregon Museum\nof Science";
    let short = line_width(&mut shaper, &fonts.library, "of Science", &stack);
    let long = line_width(&mut shaper, &fonts.library, "Oregon Museum", &stack);
    let expectations = [
        (Justify::Left, Anchor::Center, 0.0),
        (Justify::Center, Anchor::Center, 0.5),
        (Justify::Right, Anchor::Center, 1.0),
        (Justify::Auto, Anchor::Left, 0.0),
        (Justify::Auto, Anchor::BottomLeft, 0.0),
        (Justify::Auto, Anchor::TopRight, 1.0),
        (Justify::Auto, Anchor::Top, 0.5),
    ];
    for (justify, anchor, fraction) in expectations {
        let options = PointLayoutOptions { justify, anchor, max_width_em: None, ..Default::default() };
        let layout = shaper.layout_point(&fonts.library, text, &stack, &options);
        let lines = lines(&layout);
        assert_eq!(lines.len(), 2);
        assert_close(layout.width_em(), long);
        // First glyph of the second line ("o" of "of", no x offset).
        let start = lines[1][0];
        assert_close(start - layout.bounds_em[0], fraction * (long - short));
    }
}

#[test]
fn transform_and_spacing_in_layout() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let stack = [fonts.familjen_medium];
    let upper = shaper.layout_point(
        &fonts.library,
        "belmont",
        &stack,
        &PointLayoutOptions { transform: TextTransform::Uppercase, ..Default::default() },
    );
    let direct = shaper.layout_point(&fonts.library, "BELMONT", &stack, &PointLayoutOptions::default());
    assert_eq!(upper, direct);
    let spaced = shaper.layout_point(
        &fonts.library,
        "BELMONT",
        &stack,
        &PointLayoutOptions { letter_spacing_em: 0.1, ..Default::default() },
    );
    // Seven letters, six gaps: trailing spacing does not count.
    assert_close(spaced.width_em(), direct.width_em() + 0.6);
}

#[test]
fn empty_and_blank_text() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    for text in ["", "   ", "\n\n", "\u{200B}"] {
        let options = PointLayoutOptions { offset_em: [1.0, 2.0], ..Default::default() };
        let layout = shaper.layout_point(&fonts.library, text, &fonts.stack(), &options);
        assert!(layout.glyphs.is_empty(), "{text:?}");
        assert!(layout.line_count <= 1, "{text:?}");
        assert_eq!(layout.missing, 0);
        assert!(layout.bounds_em.iter().all(|v| v.is_finite()));
    }
    let layout = shaper.layout_point(&fonts.library, "", &fonts.stack(), &PointLayoutOptions::default());
    assert_eq!(layout.line_count, 0);
    assert_eq!(layout.bounds_em, [0.0; 4]);
}

#[test]
fn missing_glyphs_take_space_but_are_not_drawn() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let layout = shaper.layout_point(&fonts.library, "東京 Tower", &fonts.stack(), &PointLayoutOptions::default());
    assert_eq!(layout.missing, 2);
    assert_eq!(layout.glyphs.len(), 5);
    assert!(layout.glyphs.iter().all(|glyph| glyph.glyph != 0));
}

#[test]
fn bidi_lines_are_reordered_per_line() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let stack = [fonts.familjen_medium, fonts.noto_medium];
    // Hebrew has no glyphs here; the Latin words must keep their relative display order on each line.
    let options = PointLayoutOptions { max_width_em: Some(3.0), justify: Justify::Left, ..Default::default() };
    let layout = shaper.layout_point(&fonts.library, "Main אבג St", &stack, &options);
    assert!(layout.line_count >= 2);
    assert_eq!(layout.missing, 3);
    for line in lines(&layout) {
        assert!(line.windows(2).all(|pair| pair[0] < pair[1]), "glyphs left to right: {line:?}");
    }
}

#[test]
fn line_label_metrics() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let stack = [fonts.familjen_medium];
    let label = shaper.shape_line_label(&fonts.library, "  SE Hawthorne Blvd  ", &stack, &ShapeOptions::default());
    let run = shaper.shape(&fonts.library, "SE Hawthorne Blvd", &stack, &ShapeOptions::default());
    assert_close(label.width_em, run.advance_em());
    // Spaces are left out but still move the pen.
    assert_eq!(label.glyphs.len(), run.glyphs().len() - 2);
    let mut pen = 0.0;
    let mut visible = label.glyphs.iter();
    let text = "SE Hawthorne Blvd";
    for glyph in run.glyphs() {
        if !text[glyph.cluster as usize..].starts_with(' ') {
            let line_glyph = visible.next().unwrap();
            assert_eq!(line_glyph.glyph, glyph.glyph);
            assert_close(line_glyph.x_em, pen);
            assert_close(line_glyph.advance_em, glyph.advance_em);
        }
        pen += glyph.advance_em;
    }
    // Centred on the line: the baseline sits half a cap height below it.
    assert_close(label.baseline_offset_em, 780.0 / 1200.0 / 2.0);
    assert_eq!(label.missing, 0);

    let options = ShapeOptions { letter_spacing_em: 0.1, transform: TextTransform::Uppercase };
    let spaced = shaper.shape_line_label(&fonts.library, "Vista", &stack, &options);
    let plain = shaper.shape_line_label(&fonts.library, "VISTA", &stack, &ShapeOptions::default());
    assert_close(spaced.width_em, plain.width_em + 0.4);

    let empty = shaper.shape_line_label(&fonts.library, "   ", &stack, &ShapeOptions::default());
    assert!(empty.glyphs.is_empty());
    assert_eq!(empty.width_em, 0.0);
}

#[test]
fn layouts_reuse_buffers() {
    let fonts = fonts();
    let mut shaper = Shaper::new();
    let mut layout = TextLayout::new();
    let options = PointLayoutOptions { max_width_em: Some(6.0), ..Default::default() };
    for text in common::street_names().iter().take(50) {
        shaper.layout_point_into(&fonts.library, text, &fonts.stack(), &options, &mut layout);
        assert_eq!(layout, shaper.layout_point(&fonts.library, text, &fonts.stack(), &options));
    }
}
