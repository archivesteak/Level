//! Label layout: point labels with balanced line breaking, and the metrics line labels are placed with.

use std::ops::Range;

use icu_segmenter::LineSegmenter;
use icu_segmenter::options::LineBreakOptions;

use crate::shape::{finite_or_zero, saturating_u32};
use crate::{FontId, FontLibrary, ShapeOptions, ShapedGlyph, Shaper, TextTransform};

/// Horizontal alignment of the lines of a point label within the label's box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Justify {
    /// Lines start at the left edge.
    Left,
    /// Lines are centred.
    #[default]
    Center,
    /// Lines end at the right edge.
    Right,
    /// Aligned towards the anchor: left for the `*Left` anchors, right for the `*Right` anchors, centred otherwise.
    Auto,
}

/// Which point of a point label's box sits on the label's position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Anchor {
    /// The centre of the box.
    #[default]
    Center,
    /// The middle of the top edge: the text hangs below the point.
    Top,
    /// The middle of the bottom edge: the text sits above the point.
    Bottom,
    /// The middle of the left edge: the text extends to the right of the point.
    Left,
    /// The middle of the right edge: the text extends to the left of the point.
    Right,
    /// The top-left corner.
    TopLeft,
    /// The top-right corner.
    TopRight,
    /// The bottom-left corner.
    BottomLeft,
    /// The bottom-right corner.
    BottomRight,
}

impl Anchor {
    /// The anchor's position within the box as fractions of its width and height (0 = left/top, 1 = right/bottom).
    pub fn fractions(self) -> [f32; 2] {
        match self {
            Self::Center => [0.5, 0.5],
            Self::Top => [0.5, 0.0],
            Self::Bottom => [0.5, 1.0],
            Self::Left => [0.0, 0.5],
            Self::Right => [1.0, 0.5],
            Self::TopLeft => [0.0, 0.0],
            Self::TopRight => [1.0, 0.0],
            Self::BottomLeft => [0.0, 1.0],
            Self::BottomRight => [1.0, 1.0],
        }
    }
}

/// Options for [`Shaper::layout_point`]. Lengths are in em.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointLayoutOptions {
    /// Lines are broken so that none is wider than this, when the text has break opportunities; a single word
    /// wider than this gets a line of its own. `None` (or NaN) breaks lines only at line feeds and other mandatory
    /// breaks. Default: 10 em.
    pub max_width_em: Option<f32>,
    /// Distance between baselines. Default: 1.2 em. Non-finite values use the default.
    pub line_height_em: f32,
    /// Extra space after every cluster. See [`ShapeOptions::letter_spacing_em`]. Default: 0.
    pub letter_spacing_em: f32,
    /// Alignment of lines within the label. Default: [`Justify::Center`].
    pub justify: Justify,
    /// Which point of the label's box is placed on the label's position. Default: [`Anchor::Center`].
    pub anchor: Anchor,
    /// Offset of the whole label, x right and y down. Default: `[0, 0]`.
    pub offset_em: [f32; 2],
    /// Case conversion applied before shaping. Default: none.
    pub transform: TextTransform,
}

impl Default for PointLayoutOptions {
    fn default() -> Self {
        Self {
            max_width_em: Some(10.0),
            line_height_em: 1.2,
            letter_spacing_em: 0.0,
            justify: Justify::Center,
            anchor: Anchor::Center,
            offset_em: [0.0, 0.0],
            transform: TextTransform::None,
        }
    }
}

/// A glyph placed in a point label.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PositionedGlyph {
    /// Font the glyph comes from.
    pub font: FontId,
    /// Glyph index in that font.
    pub glyph: u32,
    /// Horizontal position of the glyph's origin (on the baseline), relative to the label's position.
    pub x_em: f32,
    /// Vertical position of the glyph's origin (its baseline), relative to the label's position, y pointing down.
    pub y_em: f32,
}

/// A laid-out point label.
///
/// Positions are in em, relative to the label's position (its anchor point), with y pointing down. Multiply by the
/// font size to get pixels. Only visible glyphs are listed: spaces and glyphs missing from every font take up
/// room but are left out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextLayout {
    /// Visible glyphs, line by line, each line left to right.
    pub glyphs: Vec<PositionedGlyph>,
    /// The label's box `[min_x, min_y, max_x, max_y]`: as wide as the widest line and `line_count × line_height`
    /// tall. Use it for collision; glyph ink can extend slightly beyond it.
    pub bounds_em: [f32; 4],
    /// Number of lines (0 for blank text).
    pub line_count: usize,
    /// Number of clusters no font in the stack could display.
    pub missing: usize,
}

impl TextLayout {
    /// Creates an empty layout.
    pub fn new() -> Self {
        Self::default()
    }

    /// Width of the label's box.
    pub fn width_em(&self) -> f32 {
        self.bounds_em[2] - self.bounds_em[0]
    }

    /// Height of the label's box.
    pub fn height_em(&self) -> f32 {
        self.bounds_em[3] - self.bounds_em[1]
    }

    /// Removes all glyphs, keeping the allocation.
    pub fn clear(&mut self) {
        self.glyphs.clear();
        self.bounds_em = [0.0; 4];
        self.line_count = 0;
        self.missing = 0;
    }
}

/// A glyph of a line label.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineGlyph {
    /// Font the glyph comes from.
    pub font: FontId,
    /// Glyph index in that font.
    pub glyph: u32,
    /// Distance along the line from the start of the text to the pen position of this glyph.
    pub x_em: f32,
    /// How far the pen moves after this glyph, including letter spacing.
    pub advance_em: f32,
    /// Horizontal offset of the glyph from the pen position.
    pub x_offset_em: f32,
    /// Vertical offset of the glyph from the baseline, y pointing down.
    pub y_offset_em: f32,
}

/// The metrics a line label is placed with: glyphs along a straight baseline, to be bent along a path elsewhere.
///
/// Lengths are in em. Visible glyphs only; spaces take up room (see [`LineGlyph::x_em`]) but are left out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LineLabelShape {
    /// Visible glyphs in display order, left to right.
    pub glyphs: Vec<LineGlyph>,
    /// Length of the text along the line, without leading and trailing spaces or trailing letter spacing.
    pub width_em: f32,
    /// Distance from the line down to the baseline that centres the text vertically on the line: half the cap
    /// height of the first font in the stack.
    pub baseline_offset_em: f32,
    /// Number of clusters no font in the stack could display.
    pub missing: usize,
}

impl LineLabelShape {
    /// Creates an empty shape.
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes all glyphs, keeping the allocation.
    pub fn clear(&mut self) {
        self.glyphs.clear();
        self.width_em = 0.0;
        self.baseline_offset_em = 0.0;
        self.missing = 0;
    }
}

/// Reusable line-breaking state, owned by the [`Shaper`].
#[derive(Default)]
pub(crate) struct LayoutScratch {
    paragraphs: Vec<Paragraph>,
    segments: Vec<BreakSegment>,
    prefix: Vec<f64>,
    best: Vec<Best>,
    lines: Vec<(u32, u32)>,
    spans: Vec<LineSpan>,
}

/// Text between mandatory breaks, without surrounding whitespace.
struct Paragraph {
    start: u32,
    segments: Range<usize>,
}

/// Text between two consecutive line-break opportunities.
struct BreakSegment {
    start: u32,
    end: u32,
    /// Start of the whitespace at the end of the segment, which disappears when a line ends here.
    trailing_start: u32,
    width: f32,
    trailing_width: f32,
}

/// Best way found to break the text up to a segment boundary.
#[derive(Clone, Copy)]
struct Best {
    lines: u32,
    cost: f64,
    previous: u32,
}

/// A laid-out line: its glyphs in the output, and its width.
struct LineSpan {
    glyphs: Range<usize>,
    width: f32,
}

/// Tolerance on the maximum line width, so a line that fits exactly is not broken by rounding.
const WIDTH_EPSILON: f64 = 1e-4;

impl Shaper {
    /// Lays out a point label: shapes `text`, breaks it into balanced lines and positions the glyphs around the
    /// label's anchor point.
    ///
    /// Lines break at Unicode line-break opportunities (UAX #14) and always at line feeds. Among the breakings with
    /// the fewest lines that fit `max_width_em`, the one with the most even line widths is chosen, so "Laurelhurst
    /// Park Community Garden" becomes two lines of similar length rather than a long line and a short one.
    pub fn layout_point(
        &mut self,
        library: &FontLibrary,
        text: &str,
        stack: &[FontId],
        options: &PointLayoutOptions,
    ) -> TextLayout {
        let mut layout = TextLayout::new();
        self.layout_point_into(library, text, stack, options, &mut layout);
        layout
    }

    /// Like [`layout_point`](Self::layout_point), but writes into `out` (replacing its contents) to reuse its
    /// allocation.
    pub fn layout_point_into(
        &mut self,
        library: &FontLibrary,
        text: &str,
        stack: &[FontId],
        options: &PointLayoutOptions,
        out: &mut TextLayout,
    ) {
        out.clear();
        let line_height = if options.line_height_em.is_finite() { options.line_height_em } else { 1.2 };
        let [offset_x, offset_y] = options.offset_em.map(finite_or_zero);
        let max_width = options.max_width_em.filter(|width| !width.is_nan());
        let [anchor_x, anchor_y] = options.anchor.fractions();
        let justify = match options.justify {
            Justify::Left => 0.0,
            Justify::Center => 0.5,
            Justify::Right => 1.0,
            Justify::Auto => anchor_x,
        };

        self.prepare(library, text, stack, options.transform, options.letter_spacing_em, |this, prepared| {
            let spacing = this.letter_spacing();
            this.find_break_segments(prepared.text);
            this.measure_break_segments();
            this.choose_lines(max_width, spacing);

            let metrics = this.primary_metrics(library);
            let baseline = (line_height - (metrics.ascent - metrics.descent)) / 2.0 + metrics.ascent;
            let mut spans = std::mem::take(&mut this.layout.spans);
            spans.clear();
            for (index, &(start, end)) in this.layout.lines.iter().enumerate() {
                let y = index as f32 * line_height + baseline;
                let first = out.glyphs.len();
                let mut pen = 0.0;
                let mut any = false;
                this.compose(prepared, start as usize, end as usize, |glyph, _| {
                    any = true;
                    if is_visible(prepared.text, glyph) {
                        out.glyphs.push(PositionedGlyph {
                            font: glyph.font,
                            glyph: glyph.glyph,
                            x_em: pen + glyph.x_offset_em,
                            y_em: y + glyph.y_offset_em,
                        });
                    }
                    pen += glyph.advance_em;
                });
                let width = if any { (pen - spacing).max(0.0) } else { 0.0 };
                spans.push(LineSpan { glyphs: first..out.glyphs.len(), width });
            }

            let block_width = spans.iter().map(|span| span.width).fold(0.0, f32::max);
            let block_height = spans.len() as f32 * line_height;
            let left = offset_x - anchor_x * block_width;
            let top = offset_y - anchor_y * block_height;
            for span in &spans {
                let dx = left + justify * (block_width - span.width);
                for glyph in &mut out.glyphs[span.glyphs.clone()] {
                    glyph.x_em += dx;
                    glyph.y_em += top;
                }
            }
            out.bounds_em = [left, top, left + block_width, top + block_height];
            out.line_count = spans.len();
            out.missing = this.missing;
            this.layout.spans = spans;
        });
    }

    /// Shapes a line label: the glyphs, their advances and offsets along a straight baseline, the total length, and
    /// the vertical offset that centres the text on the line. Leading and trailing whitespace is ignored and line
    /// feeds produce no glyphs.
    pub fn shape_line_label(
        &mut self,
        library: &FontLibrary,
        text: &str,
        stack: &[FontId],
        options: &ShapeOptions,
    ) -> LineLabelShape {
        let mut shape = LineLabelShape::new();
        self.shape_line_label_into(library, text, stack, options, &mut shape);
        shape
    }

    /// Like [`shape_line_label`](Self::shape_line_label), but writes into `out` (replacing its contents) to reuse
    /// its allocation.
    pub fn shape_line_label_into(
        &mut self,
        library: &FontLibrary,
        text: &str,
        stack: &[FontId],
        options: &ShapeOptions,
        out: &mut LineLabelShape,
    ) {
        out.clear();
        self.prepare(library, text, stack, options.transform, options.letter_spacing_em, |this, prepared| {
            let text = prepared.text;
            let start = text.len() - text.trim_start().len();
            let end = text.trim_end().len().max(start);
            let mut pen = 0.0;
            let mut any = false;
            this.compose(prepared, start, end, |glyph, _| {
                any = true;
                if is_visible(text, glyph) {
                    out.glyphs.push(LineGlyph {
                        font: glyph.font,
                        glyph: glyph.glyph,
                        x_em: pen,
                        advance_em: glyph.advance_em,
                        x_offset_em: glyph.x_offset_em,
                        y_offset_em: glyph.y_offset_em,
                    });
                }
                pen += glyph.advance_em;
            });
            out.width_em = if any { (pen - this.letter_spacing()).max(0.0) } else { 0.0 };
            out.baseline_offset_em = this.primary_metrics(library).cap_height / 2.0;
            out.missing = this.missing;
        });
    }

    /// Splits the text into paragraphs at mandatory breaks, and each paragraph into segments between line-break
    /// opportunities.
    fn find_break_segments(&mut self, text: &str) {
        let scratch = &mut self.layout;
        scratch.paragraphs.clear();
        scratch.segments.clear();
        let segmenter = LineSegmenter::new_for_non_complex_scripts(LineBreakOptions::default());
        let mut add_paragraph = |start: usize, end: usize| {
            let slice = &text[start..end];
            let trimmed_start = start + (slice.len() - slice.trim_start().len());
            let trimmed_end = start + slice.trim_end().len();
            let first_segment = scratch.segments.len();
            if trimmed_start < trimmed_end {
                let mut previous = trimmed_start;
                for position in segmenter.segment_str(&text[trimmed_start..trimmed_end]) {
                    let position = trimmed_start + position;
                    if position <= previous {
                        continue;
                    }
                    let piece = &text[previous..position];
                    scratch.segments.push(BreakSegment {
                        start: saturating_u32(previous),
                        end: saturating_u32(position),
                        trailing_start: saturating_u32(previous + piece.trim_end().len()),
                        width: 0.0,
                        trailing_width: 0.0,
                    });
                    previous = position;
                }
            }
            scratch.paragraphs.push(Paragraph {
                start: saturating_u32(trimmed_start),
                segments: first_segment..scratch.segments.len(),
            });
        };
        let mut start = 0;
        let mut chars = text.char_indices().peekable();
        while let Some((index, c)) = chars.next() {
            if is_mandatory_break(c) {
                add_paragraph(start, index);
                start = index + c.len_utf8();
                if c == '\r' && chars.next_if(|&(_, next)| next == '\n').is_some() {
                    start += 1;
                }
            }
        }
        add_paragraph(start, text.len());

        // Blank lines at the start and end of the text are dropped; blank lines between text are kept.
        let paragraphs = &mut scratch.paragraphs;
        while paragraphs.last().is_some_and(|paragraph| paragraph.segments.is_empty()) {
            paragraphs.pop();
        }
        let leading_blank = paragraphs.iter().take_while(|paragraph| paragraph.segments.is_empty()).count();
        paragraphs.drain(..leading_blank);
    }

    /// Adds up the advances of the glyphs in each break segment, and of its trailing whitespace.
    fn measure_break_segments(&mut self) {
        let segments = &mut self.layout.segments;
        for glyph in &self.glyphs {
            let index = segments.partition_point(|segment| segment.end <= glyph.cluster);
            if let Some(segment) = segments.get_mut(index)
                && segment.start <= glyph.cluster
            {
                segment.width += glyph.advance_em;
                if glyph.cluster >= segment.trailing_start {
                    segment.trailing_width += glyph.advance_em;
                }
            }
        }
    }

    /// Chooses line breaks for every paragraph and stores the lines' text ranges in `layout.lines`.
    fn choose_lines(&mut self, max_width: Option<f32>, spacing: f32) {
        let LayoutScratch { paragraphs, segments, prefix, best, lines, .. } = &mut self.layout;
        lines.clear();
        let spacing = f64::from(spacing);
        for paragraph in paragraphs.iter() {
            let segments = &segments[paragraph.segments.clone()];
            let count = segments.len();
            let (Some(first), Some(last)) = (segments.first(), segments.last()) else {
                lines.push((paragraph.start, paragraph.start));
                continue;
            };
            let Some(max_width) = max_width else {
                lines.push((first.start, last.trailing_start));
                continue;
            };
            prefix.clear();
            prefix.push(0.0);
            let mut sum = 0.0;
            for segment in segments {
                sum += f64::from(segment.width);
                prefix.push(sum);
            }
            // Width of a line made of segments i..j, without the trailing whitespace and letter spacing.
            let width = |i: usize, j: usize| {
                (prefix[j] - prefix[i] - f64::from(segments[j - 1].trailing_width) - spacing).max(0.0)
            };
            let limit = f64::from(max_width) + WIDTH_EPSILON;
            // A single segment always makes a line, even when it is too wide.
            let fits = |i: usize, j: usize| j == i + 1 || width(i, j) <= limit;

            // The greedy breaking has the fewest possible lines.
            let mut line_count = 0u32;
            let mut i = 0;
            while i < count {
                let mut j = i + 1;
                while j < count && fits(i, j + 1) {
                    j += 1;
                }
                line_count += 1;
                i = j;
            }
            let target = width(0, count) / f64::from(line_count);

            // Among breakings with the fewest lines, minimise the squared deviation from the average line width.
            best.clear();
            best.resize(count + 1, Best { lines: u32::MAX, cost: f64::INFINITY, previous: 0 });
            best[0] = Best { lines: 0, cost: 0.0, previous: 0 };
            for j in 1..=count {
                for i in (0..j).rev() {
                    if !fits(i, j) {
                        break;
                    }
                    let from = best[i];
                    if from.lines == u32::MAX {
                        continue;
                    }
                    let deviation = width(i, j) - target;
                    let candidate = Best {
                        lines: from.lines + 1,
                        cost: from.cost + deviation * deviation,
                        previous: saturating_u32(i),
                    };
                    if (candidate.lines, candidate.cost) < (best[j].lines, best[j].cost) {
                        best[j] = candidate;
                    }
                }
            }
            let first_line = lines.len();
            let mut j = count;
            while j > 0 {
                let i = best[j].previous as usize;
                lines.push((segments[i].start, segments[j - 1].trailing_start));
                j = i;
            }
            lines[first_line..].reverse();
        }
    }
}

/// Whether a glyph draws something: not a space, and not a missing glyph.
fn is_visible(text: &str, glyph: &ShapedGlyph) -> bool {
    glyph.glyph != 0
        && !text.get(glyph.cluster as usize..).and_then(|rest| rest.chars().next()).is_some_and(char::is_whitespace)
}

/// Characters after which a line must break (UAX #14 classes BK, CR, LF and NL).
fn is_mandatory_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}')
}
