//! Shaping: text → glyphs, with font fallback, bidirectional text, case transforms and letter spacing.

use std::ops::Range;

use harfrust::{
    BufferFlags, Feature, GlyphBuffer, GlyphInfo, GlyphPosition, Script, ShapePlan, ShaperData, Tag, UnicodeBuffer,
};
use skrifa::FontRef;
use skrifa::raw::TableProvider as _;
use unicode_bidi::{BidiClass, BidiInfo};

use crate::layout::LayoutScratch;
use crate::{FontId, FontLibrary, FontMetrics, script};

/// Case conversion applied to text before it is shaped.
///
/// Conversions use the full Unicode case mappings (ß becomes SS, a final Σ becomes ς). Glyph clusters still point
/// into the original text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextTransform {
    /// Shape the text as it is.
    #[default]
    None,
    /// Convert to upper case.
    Uppercase,
    /// Convert to lower case.
    Lowercase,
}

/// Direction in which a run of glyphs reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Left to right (Latin, Greek, Cyrillic, CJK…).
    #[default]
    LeftToRight,
    /// Right to left (Hebrew, Arabic…).
    RightToLeft,
}

impl Direction {
    fn from_rtl(rtl: bool) -> Self {
        if rtl { Self::RightToLeft } else { Self::LeftToRight }
    }
}

/// Options for [`Shaper::shape`] and [`Shaper::shape_line_label`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShapeOptions {
    /// Case conversion applied before shaping.
    pub transform: TextTransform,
    /// Extra space added after every cluster, in em. Non-zero spacing also turns off optional ligatures (`liga`,
    /// `clig`, `dlig`, `hlig`), so spaced-out text never shows a squeezed "fi". Non-finite values count as 0.
    pub letter_spacing_em: f32,
}

/// One shaped glyph. Lengths are in em (multiples of the font size); offsets use y pointing down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapedGlyph {
    /// Font the glyph comes from.
    pub font: FontId,
    /// Glyph index in that font. 0 is the font's "missing glyph" (`.notdef`).
    pub glyph: u32,
    /// Byte offset, in the text passed to the shaper, of the first character of the cluster (the smallest unit
    /// the shaper did not split, such as a letter with its accents or a ligature) this glyph belongs to.
    pub cluster: u32,
    /// How far the pen moves after this glyph, including letter spacing.
    pub advance_em: f32,
    /// Horizontal offset of the glyph from the pen position.
    pub x_offset_em: f32,
    /// Vertical offset of the glyph from the baseline; negative moves it up (for example a raised accent).
    pub y_offset_em: f32,
}

/// Consecutive glyphs that share a font and a direction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextRun {
    /// Font of every glyph in the run.
    pub font: FontId,
    /// Reading direction the run was shaped in.
    pub direction: Direction,
    /// The run's glyphs, as indices into [`ShapedRun::glyphs`].
    pub glyphs: Range<usize>,
}

/// A line of text shaped into glyphs, in visual (left-to-right display) order.
///
/// Reuse one `ShapedRun` with [`Shaper::shape_into`] to avoid allocating for every string.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShapedRun {
    glyphs: Vec<ShapedGlyph>,
    runs: Vec<TextRun>,
    advance_em: f32,
    missing: usize,
}

impl ShapedRun {
    /// Creates an empty run.
    pub fn new() -> Self {
        Self::default()
    }

    /// The glyphs, left to right as displayed. Spaces are included.
    pub fn glyphs(&self) -> &[ShapedGlyph] {
        &self.glyphs
    }

    /// The glyphs grouped into runs of one font and direction, left to right as displayed.
    pub fn runs(&self) -> &[TextRun] {
        &self.runs
    }

    /// Sum of all glyph advances: where the pen ends up after the last glyph.
    pub fn advance_em(&self) -> f32 {
        self.advance_em
    }

    /// Number of clusters that no font in the stack could display. Their glyphs are glyph 0 of the last font in
    /// the stack.
    pub fn missing(&self) -> usize {
        self.missing
    }

    /// Whether there are no glyphs.
    pub fn is_empty(&self) -> bool {
        self.glyphs.is_empty()
    }

    /// Removes all glyphs, keeping the allocations.
    pub fn clear(&mut self) {
        self.glyphs.clear();
        self.runs.clear();
        self.advance_em = 0.0;
        self.missing = 0;
    }
}

/// Shapes text into glyphs and lays out labels.
///
/// A `Shaper` holds per-font shaping data (built on first use of each font), cached shaping plans and reusable
/// buffers, so each worker thread should own one and keep it. It works with any [`FontLibrary`]; the per-font data
/// is keyed by the font itself, so a shaper can move between libraries.
///
/// Shaping handles, for every string:
/// - **font fallback**: clusters the first font of the stack cannot display are shaped again with the next font and
///   spliced back in, across the whole stack;
/// - **bidirectional text**: when the text contains right-to-left characters it is split into directional runs
///   (Unicode bidi algorithm), each shaped in its own direction and reordered for display;
/// - **scripts**: runs are split by writing system, so each is shaped with its own rules;
/// - **case transforms** and **letter spacing**.
pub struct Shaper {
    /// Per-font shaping data, indexed by [`FontId::index`].
    fonts: Vec<Option<FontCache>>,
    /// One Unicode buffer per fallback depth.
    buffers: Vec<UnicodeBuffer>,
    /// Features that turn optional ligatures off, used with letter spacing.
    no_ligatures: [Feature; 4],

    // Per-call state.
    /// The valid, de-duplicated font stack.
    stack: Vec<FontId>,
    /// Transformed text.
    text: String,
    /// For each byte of `text` (and one past the end), the byte offset in the original text.
    offsets: Vec<u32>,
    /// Shaped glyphs of all segments. Clusters are byte offsets into the shaped (transformed) text.
    pub(crate) glyphs: Vec<ShapedGlyph>,
    /// Shaped segments in logical order.
    pub(crate) segments: Vec<Segment>,
    /// Index of the first segment of the script run being shaped; segments are never merged across runs.
    run_first_segment: usize,
    /// Missing clusters.
    pub(crate) missing: usize,
    letter_spacing: f32,

    /// Line-breaking and layout scratch space.
    pub(crate) layout: LayoutScratch,
}

/// Shaping data of one font.
struct FontCache {
    /// [`FontLibrary`] uid of the font this data was built for.
    uid: u64,
    data: ShaperData,
    /// 1 / units per em.
    scale: f32,
    plans: Vec<CachedPlan>,
}

struct CachedPlan {
    direction: harfrust::Direction,
    script: Script,
    no_ligatures: bool,
    plan: ShapePlan,
}

/// A piece of shaped text: one font, one direction, contiguous in logical order.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Segment {
    pub(crate) font: FontId,
    pub(crate) rtl: bool,
    /// Text range (in the shaped text), logical order.
    pub(crate) start: u32,
    pub(crate) end: u32,
    /// Glyph range in [`Shaper::glyphs`]; glyphs inside are in visual order.
    pub(crate) glyph_start: u32,
    pub(crate) glyph_end: u32,
}

/// The text being shaped, after the case transform, with its bidi analysis.
pub(crate) struct Prepared<'t> {
    pub(crate) text: &'t str,
    pub(crate) bidi: Option<&'t BidiInfo<'t>>,
    pub(crate) transformed: bool,
}

impl Default for Shaper {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Shaper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shaper").field("cached_fonts", &self.fonts.iter().flatten().count()).finish_non_exhaustive()
    }
}

impl Shaper {
    /// Creates a shaper with empty caches.
    pub fn new() -> Self {
        let off = |tag: &[u8; 4]| Feature::new(Tag::new(tag), 0, ..);
        Self {
            fonts: Vec::new(),
            buffers: Vec::new(),
            no_ligatures: [off(b"liga"), off(b"clig"), off(b"dlig"), off(b"hlig")],
            stack: Vec::new(),
            text: String::new(),
            offsets: Vec::new(),
            glyphs: Vec::new(),
            segments: Vec::new(),
            run_first_segment: 0,
            missing: 0,
            letter_spacing: 0.0,
            layout: LayoutScratch::default(),
        }
    }

    /// Shapes `text` as a single line with the font stack `stack` (first font preferred).
    ///
    /// Fonts in the stack that are not in `library` are skipped. With an empty stack every character is missing
    /// and there are no glyphs. Control characters (such as line feeds) produce no glyphs.
    pub fn shape(&mut self, library: &FontLibrary, text: &str, stack: &[FontId], options: &ShapeOptions) -> ShapedRun {
        let mut run = ShapedRun::new();
        self.shape_into(library, text, stack, options, &mut run);
        run
    }

    /// Like [`shape`](Self::shape), but writes into `out` (replacing its contents) to reuse its allocations.
    pub fn shape_into(
        &mut self,
        library: &FontLibrary,
        text: &str,
        stack: &[FontId],
        options: &ShapeOptions,
        out: &mut ShapedRun,
    ) {
        out.clear();
        self.prepare(library, text, stack, options.transform, options.letter_spacing_em, |this, prepared| {
            let mut pen = 0.0;
            this.compose(prepared, 0, prepared.text.len(), |glyph, direction| {
                let index = out.glyphs.len();
                match out.runs.last_mut() {
                    Some(run) if run.font == glyph.font && run.direction == direction && run.glyphs.end == index => {
                        run.glyphs.end += 1;
                    }
                    _ => out.runs.push(TextRun { font: glyph.font, direction, glyphs: index..index + 1 }),
                }
                out.glyphs.push(ShapedGlyph { cluster: this.original_offset(prepared, glyph.cluster), ..*glyph });
                pen += glyph.advance_em;
            });
            out.advance_em = pen;
            out.missing = this.missing;
        });
    }

    /// Transforms and analyses `text`, shapes it into [`Self::segments`], then calls `f`.
    pub(crate) fn prepare<R>(
        &mut self,
        library: &FontLibrary,
        text: &str,
        stack: &[FontId],
        transform: TextTransform,
        letter_spacing_em: f32,
        f: impl FnOnce(&mut Self, &Prepared<'_>) -> R,
    ) -> R {
        self.stack.clear();
        for &font in stack {
            if library.metrics(font).is_some() && !self.stack.contains(&font) {
                self.stack.push(font);
            }
        }
        self.letter_spacing = finite_or_zero(letter_spacing_em);
        self.glyphs.clear();
        self.segments.clear();
        self.missing = 0;

        let transformed = transform != TextTransform::None;
        let mut buffer = std::mem::take(&mut self.text);
        let text = if transformed {
            transform_into(text, transform, &mut buffer, &mut self.offsets);
            buffer.as_str()
        } else {
            text
        };
        let bidi = needs_bidi(text).then(|| BidiInfo::new(text, None));
        self.shape_logical(library, text, bidi.as_ref());
        let result = f(self, &Prepared { text, bidi: bidi.as_ref(), transformed });
        drop(bidi);
        self.text = buffer;
        result
    }

    /// Maps a byte offset in the shaped text to the caller's text.
    #[inline]
    pub(crate) fn original_offset(&self, prepared: &Prepared<'_>, offset: u32) -> u32 {
        if prepared.transformed { self.offsets.get(offset as usize).copied().unwrap_or(offset) } else { offset }
    }

    /// Metrics of the first font of the current stack, which set the line box.
    pub(crate) fn primary_metrics(&self, library: &FontLibrary) -> FontMetrics {
        self.stack.first().and_then(|&font| library.metrics(font).copied()).unwrap_or(FontMetrics {
            units_per_em: 1000,
            ascent: 0.8,
            descent: -0.2,
            line_gap: 0.0,
            cap_height: 0.7,
            x_height: 0.5,
        })
    }

    /// The letter spacing of the current call.
    pub(crate) fn letter_spacing(&self) -> f32 {
        self.letter_spacing
    }

    /// Shapes the whole text into segments in logical order.
    fn shape_logical(&mut self, library: &FontLibrary, text: &str, bidi: Option<&BidiInfo<'_>>) {
        if self.stack.is_empty() {
            self.missing = text.chars().filter(|c| !c.is_whitespace() && !c.is_control()).count();
            return;
        }
        let Some(bidi) = bidi else {
            self.shape_level_run(library, text, 0, text.len(), false);
            return;
        };
        let mut start = 0;
        while start < text.len() {
            let Some(&level) = bidi.levels.get(start) else { break };
            let end = text[start..]
                .char_indices()
                .find(|&(offset, _)| bidi.levels.get(start + offset) != Some(&level))
                .map_or(text.len(), |(offset, _)| start + offset);
            self.shape_level_run(library, text, start, end, level.is_rtl());
            start = end;
        }
    }

    /// Shapes one run of a single bidi level, split into script runs.
    fn shape_level_run(&mut self, library: &FontLibrary, text: &str, start: usize, end: usize, rtl: bool) {
        script::itemize(&text[start..end], harfrust::script::LATIN, |run_start, run_end, script| {
            self.run_first_segment = self.segments.len();
            self.shape_with_fallback(library, text, start + run_start, start + run_end, rtl, script, 0);
            if rtl {
                // Segments come out in visual order; store them in logical order.
                self.segments[self.run_first_segment..].reverse();
            }
        });
    }

    /// Shapes `text[start..end]` with font `stack[depth]`, re-shaping clusters it cannot display with the next font.
    #[allow(clippy::too_many_arguments)]
    fn shape_with_fallback(
        &mut self,
        library: &FontLibrary,
        text: &str,
        start: usize,
        end: usize,
        rtl: bool,
        script: Script,
        depth: usize,
    ) {
        let Some(&font_id) = self.stack.get(depth) else { return };
        let Some((font, uid)) = library.font_ref_and_uid(font_id) else { return };
        if self.buffers.len() <= depth {
            self.buffers.resize_with(depth + 1, UnicodeBuffer::new);
        }
        let mut buffer = std::mem::take(&mut self.buffers[depth]);
        buffer.push_str(&text[start..end]);
        buffer.set_pre_context(&text[..start]);
        buffer.set_post_context(&text[end..]);
        let direction = if rtl { harfrust::Direction::RightToLeft } else { harfrust::Direction::LeftToRight };
        buffer.set_direction(direction);
        buffer.set_script(script);
        let mut flags = BufferFlags::REMOVE_DEFAULT_IGNORABLES;
        if start == 0 {
            flags |= BufferFlags::BEGINNING_OF_TEXT;
        }
        if end == text.len() {
            flags |= BufferFlags::END_OF_TEXT;
        }
        buffer.set_flags(flags);

        let no_ligatures = self.letter_spacing != 0.0;
        let features: &[Feature] = if no_ligatures { &self.no_ligatures } else { &[] };
        let cache = font_cache(&mut self.fonts, font_id, uid, &font);
        let scale = cache.scale;
        let output = cache.shape(&font, buffer, direction, script, no_ligatures, features);

        let infos = output.glyph_infos();
        let positions = output.glyph_positions();
        let count = infos.len();
        let last_font = depth + 1 >= self.stack.len();
        let mut i = 0;
        while i < count {
            let cluster = infos[i].cluster as usize;
            let j = group_end(infos, i);
            let missing = has_notdef(&infos[i..j]);
            if missing && !last_font {
                // Extend over every following cluster that is also missing, and shape them with the next font.
                let mut k = j;
                while k < count {
                    let next = group_end(infos, k);
                    if !has_notdef(&infos[k..next]) {
                        break;
                    }
                    k = next;
                }
                let (span_start, span_end) = if rtl {
                    (
                        start + infos[k - 1].cluster as usize,
                        if i > 0 { start + infos[i - 1].cluster as usize } else { end },
                    )
                } else {
                    (start + cluster, if k < count { start + infos[k].cluster as usize } else { end })
                };
                self.shape_with_fallback(library, text, span_start, span_end, rtl, script, depth + 1);
                i = k;
                continue;
            }
            let group_start = start + cluster;
            let group_end = if rtl {
                if i > 0 { start + infos[i - 1].cluster as usize } else { end }
            } else if j < count {
                start + infos[j].cluster as usize
            } else {
                end
            };
            self.emit_group(text, font_id, rtl, group_start, group_end, &infos[i..j], &positions[i..j], scale, missing);
            i = j;
        }
        self.buffers[depth] = output.clear();
    }

    /// Appends the glyphs of one cluster to the current segment.
    #[allow(clippy::too_many_arguments)]
    fn emit_group(
        &mut self,
        text: &str,
        font: FontId,
        rtl: bool,
        group_start: usize,
        group_end: usize,
        infos: &[GlyphInfo],
        positions: &[GlyphPosition],
        scale: f32,
        missing: bool,
    ) {
        if text.get(group_start..).and_then(|rest| rest.chars().next()).is_some_and(char::is_control) {
            return;
        }
        if missing {
            self.missing += 1;
        }
        let glyph_start = self.glyphs.len();
        let cluster = saturating_u32(group_start);
        for (info, position) in infos.iter().zip(positions) {
            self.glyphs.push(ShapedGlyph {
                font,
                glyph: info.glyph_id,
                cluster,
                advance_em: position.x_advance as f32 * scale,
                x_offset_em: position.x_offset as f32 * scale,
                y_offset_em: -(position.y_offset as f32) * scale,
            });
        }
        if self.letter_spacing != 0.0
            && let Some(last) = self.glyphs.last_mut()
        {
            last.advance_em += self.letter_spacing;
        }
        let glyph_end = self.glyphs.len();
        let (start, end) = (saturating_u32(group_start), saturating_u32(group_end));
        if self.segments.len() > self.run_first_segment
            && let Some(segment) = self.segments.last_mut()
            && segment.font == font
            && segment.glyph_end as usize == glyph_start
        {
            segment.glyph_end = saturating_u32(glyph_end);
            segment.start = segment.start.min(start);
            segment.end = segment.end.max(end);
        } else {
            self.segments.push(Segment {
                font,
                rtl,
                start,
                end,
                glyph_start: saturating_u32(glyph_start),
                glyph_end: saturating_u32(glyph_end),
            });
        }
    }

    /// Calls `emit` for every glyph whose cluster lies in `start..end` of the shaped text, in visual order.
    pub(crate) fn compose(
        &self,
        prepared: &Prepared<'_>,
        start: usize,
        end: usize,
        mut emit: impl FnMut(&ShapedGlyph, Direction),
    ) {
        if start >= end {
            return;
        }
        let Some(bidi) = prepared.bidi else {
            self.compose_range(start, end, false, &mut emit);
            return;
        };
        for paragraph in &bidi.paragraphs {
            let line = paragraph.range.start.max(start)..paragraph.range.end.min(end);
            if line.is_empty() {
                continue;
            }
            let (levels, runs) = bidi.visual_runs(paragraph, line.clone());
            for run in runs {
                let rtl = levels.get(run.start).is_some_and(|level| level.is_rtl());
                self.compose_range(run.start.max(line.start), run.end.min(line.end), rtl, &mut emit);
            }
        }
    }

    /// Emits the glyphs of `start..end`, a range of one direction, with its segments in visual order.
    fn compose_range(&self, start: usize, end: usize, rtl: bool, emit: &mut impl FnMut(&ShapedGlyph, Direction)) {
        let (start, end) = (saturating_u32(start), saturating_u32(end));
        let first = self.segments.partition_point(|segment| segment.end <= start);
        let last = first + self.segments[first..].partition_point(|segment| segment.start < end);
        let segments = &self.segments[first..last];
        let mut emit_segment = |segment: &Segment| {
            let glyphs = &self.glyphs[segment.glyph_start as usize..segment.glyph_end as usize];
            // Clusters increase along a left-to-right segment and decrease along a right-to-left one.
            let (from, to) = if segment.rtl {
                (glyphs.partition_point(|g| g.cluster >= end), glyphs.partition_point(|g| g.cluster >= start))
            } else {
                (glyphs.partition_point(|g| g.cluster < start), glyphs.partition_point(|g| g.cluster < end))
            };
            let direction = Direction::from_rtl(segment.rtl);
            for glyph in glyphs.get(from..to).unwrap_or_default() {
                emit(glyph, direction);
            }
        };
        if rtl {
            segments.iter().rev().for_each(&mut emit_segment);
        } else {
            segments.iter().for_each(&mut emit_segment);
        }
    }
}

impl FontCache {
    /// Shapes `buffer` with this font, creating and caching the shaping plan on first use.
    fn shape(
        &mut self,
        font: &FontRef<'_>,
        buffer: UnicodeBuffer,
        direction: harfrust::Direction,
        script: Script,
        no_ligatures: bool,
        features: &[Feature],
    ) -> GlyphBuffer {
        let shaper = self.data.shaper(font).build();
        let index = match self
            .plans
            .iter()
            .position(|p| p.direction == direction && p.script == script && p.no_ligatures == no_ligatures)
        {
            Some(index) => index,
            None => {
                let plan = ShapePlan::new(&shaper, direction, Some(script), None, features);
                self.plans.push(CachedPlan { direction, script, no_ligatures, plan });
                self.plans.len() - 1
            }
        };
        shaper.shape(buffer, harfrust::ShapeOptions::new().plan(Some(&self.plans[index].plan)).features(features))
    }
}

/// Returns the shaping data for `font`, building it if the slot is empty or holds another font's data.
fn font_cache<'a>(
    fonts: &'a mut Vec<Option<FontCache>>,
    id: FontId,
    uid: u64,
    font: &FontRef<'_>,
) -> &'a mut FontCache {
    let index = id.index();
    if fonts.len() <= index {
        fonts.resize_with(index + 1, || None);
    }
    let slot = &mut fonts[index];
    if slot.as_ref().is_some_and(|cache| cache.uid != uid) {
        *slot = None;
    }
    slot.get_or_insert_with(|| {
        let upem = font.head().map(|head| head.units_per_em()).unwrap_or(1000).max(1);
        FontCache { uid, data: ShaperData::new(font), scale: 1.0 / f32::from(upem), plans: Vec::new() }
    })
}

/// End of the cluster starting at glyph `start`.
#[inline]
fn group_end(infos: &[GlyphInfo], start: usize) -> usize {
    let cluster = infos[start].cluster;
    start + 1 + infos[start + 1..].iter().take_while(|info| info.cluster == cluster).count()
}

#[inline]
fn has_notdef(infos: &[GlyphInfo]) -> bool {
    infos.iter().any(|info| info.glyph_id == 0)
}

#[inline]
pub(crate) fn saturating_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[inline]
pub(crate) fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

/// Whether the text needs the bidi algorithm: it has right-to-left letters, Arabic digits or right-to-left
/// embeddings. Everything below U+0590 is left-to-right or neutral.
fn needs_bidi(text: &str) -> bool {
    text.chars().any(|c| {
        c >= '\u{0590}'
            && matches!(
                unicode_bidi::bidi_class(c),
                BidiClass::R
                    | BidiClass::AL
                    | BidiClass::AN
                    | BidiClass::RLE
                    | BidiClass::RLO
                    | BidiClass::RLI
                    | BidiClass::FSI
            )
    })
}

/// Writes the case-converted `text` into `out`, and for each byte of `out` (plus one past the end) the offset of the
/// character in `text` it came from.
fn transform_into(text: &str, transform: TextTransform, out: &mut String, offsets: &mut Vec<u32>) {
    out.clear();
    offsets.clear();
    let mut push = |c: char, origin: usize| {
        out.push(c);
        offsets.extend(std::iter::repeat_n(saturating_u32(origin), c.len_utf8()));
    };
    match transform {
        TextTransform::None => {
            for (index, c) in text.char_indices() {
                push(c, index);
            }
        }
        TextTransform::Uppercase => {
            for (index, c) in text.char_indices() {
                c.to_uppercase().for_each(|upper| push(upper, index));
            }
        }
        TextTransform::Lowercase if text.contains('Σ') => {
            // Σ lowers to ς at the end of a word: let the standard library apply that context rule, then line the
            // result up with the input. Every other character lowers independently of its neighbours.
            let lower = text.to_lowercase();
            let mut lowered = lower.chars();
            for (index, c) in text.char_indices() {
                for _ in c.to_lowercase() {
                    if let Some(l) = lowered.next() {
                        push(l, index);
                    }
                }
            }
        }
        TextTransform::Lowercase => {
            for (index, c) in text.char_indices() {
                c.to_lowercase().for_each(|lower| push(lower, index));
            }
        }
    }
    offsets.push(saturating_u32(text.len()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transformed(text: &str, transform: TextTransform) -> (String, Vec<u32>) {
        let (mut out, mut offsets) = (String::new(), Vec::new());
        transform_into(text, transform, &mut out, &mut offsets);
        (out, offsets)
    }

    #[test]
    fn uppercase_maps_offsets_back() {
        let (out, offsets) = transformed("straße", TextTransform::Uppercase);
        assert_eq!(out, "STRASSE");
        // "ß" is at byte 4 of the input and becomes "SS" at bytes 4 and 5.
        assert_eq!(&offsets[..], &[0, 1, 2, 3, 4, 4, 6, 7]);
    }

    #[test]
    fn lowercase_final_sigma() {
        let (out, offsets) = transformed("ΟΔΟΣ ΣΟΦΙΑΣ", TextTransform::Lowercase);
        assert_eq!(out, "οδος σοφιας");
        assert_eq!(offsets.len(), out.len() + 1);
        assert_eq!(*offsets.last().unwrap(), "ΟΔΟΣ ΣΟΦΙΑΣ".len() as u32);
        let (out, _) = transformed("İstanbul", TextTransform::Lowercase);
        assert_eq!(out, "i̇stanbul");
    }

    #[test]
    fn bidi_detection() {
        assert!(!needs_bidi("Hawthorne Boulevard"));
        assert!(!needs_bidi("Αθήνα Москва Việt Nam 東京"));
        assert!(needs_bidi("Café שלום"));
        assert!(needs_bidi("مقهى"));
        assert!(needs_bidi("\u{202E}abc"));
    }
}
