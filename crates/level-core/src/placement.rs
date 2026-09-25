//! Label placement: which symbols show, where variable-anchor text goes, and how labels fade in and out.
//!
//! Runs on the GPU thread, in three parts:
//!
//! - [`CrossTileIndex`] gives every label a **cross-tile id** that survives tile changes: the same label in a parent
//!   tile and its children, or in a rebuilt tile, gets the same id, so its state carries over and a zoom never
//!   re-fades it. It is updated as tiles are added and removed.
//! - [`CollisionGrid`] answers "does this shape hit anything placed so far?" within one pass.
//! - [`Placement`] runs **passes**: given every symbol projected to the screen, in priority order, it decides which
//!   ones show and keeps each id's state (opacity, text variant) from pass to pass. Between passes it answers opacity
//!   queries for every frame.
//!
//! # A pass
//!
//! Greedy, in the caller's order. Each [`Candidate`] is tested against the shapes placed before it: its icon box, then
//! its text (each variable-anchor box in turn, or every circle of a line label). What fits is placed, and its shapes
//! go into the grid as obstacles for everything after it. A shape must also be **in range**, touching the viewport or
//! the margin around it ([`DEFAULT_MARGIN`]): labels just off screen are placed (and block others), so they're ready
//! when they scroll in, and labels crossing the edge collide with those inside.
//!
//! - Text and icon go together: if either doesn't fit, neither shows. [`optional`](Candidate::optional) text may drop
//!   out alone, leaving the icon. Text never shows without its icon.
//! - [`allow_overlap`](Candidate::allow_overlap): shown whenever in range, whatever it hits; it still blocks what comes
//!   after. [`ignore_placement`](Candidate::ignore_placement): never blocks anything.
//! - Variable anchors: the first variant that fits is placed, but the variant placed last time is tried first, so a
//!   label doesn't hop between anchors while its old spot is still free.
//! - Optional text that the last pass hid (its icon shown alone) is tried after every candidate, as a newcomer would
//!   be: getting its text back never displaces a label that is on screen.
//!
//! A pass is a pure function of the candidates, their order and the state left by earlier passes: the same inputs
//! always give the same result. Where the per-id state is stored (its slot, the hash map indexing it) depends on the
//! history, but nothing decided depends on that.
//!
//! # The priority contract
//!
//! The caller sorts candidates, highest priority first, by:
//!
//! 1. **layer order** (MapLibre places the topmost symbol layer first, so what's drawn on top wins),
//! 2. **sort key**, lowest first,
//! 3. **placed in the last pass first, longest placed first**: [`Placement::placed_since`], `None` last. This is what
//!    stops flicker. A label on screen keeps its place against newcomers of the same rank, and since placed labels
//!    keep their relative order from pass to pass, a pass reproduces every decision of the one before whenever nothing
//!    moved relative to anything else (a pan): labels only change as they cross the margin. Sorting placed labels by
//!    id instead would let one that entered later jump ahead of an older one and win a contested spot,
//! 4. **id**, so ties never depend on tile order, load order or hash order.
//!
//! Obstacles that must always win (markers, the location puck, overlays) go first, with `allow_overlap`.
//!
//! The same id may appear more than once in a pass: a label in a fallback parent and in its child, both drawn while the
//! child loads. The first occurrence is the symbol; the others are marked
//! [`duplicate`](SymbolPlacement::duplicate), are never drawn and block nothing. Put the instance from the tile you'd
//! rather draw first.
//!
//! # Fades
//!
//! A pass sets each id's **target** (placed or not, for text and icon separately). Opacity then moves linearly toward
//! it at a constant rate, taking [`FADE_DURATION_NS`] (200 ms) from 0 to 1, and reverses mid-fade if a later pass
//! changes the target. [`Placement::opacity`] computes it for any instant from the opacity at the last pass, so
//! frames between passes need no work. Ids missing from a pass fade out.
//!
//! A symbol that is **entirely off screen** when a pass decides it jumps straight to its target instead: nobody can see
//! the jump, and a label panned or flung into view then arrives fully drawn instead of fading in on screen. MapLibre
//! does this only for an id's first placement (its `skipFade`); doing it for every off-screen decision also covers
//! labels that were placed, then hidden, while off screen. Labels placed for the first time on screen fade in.
//!
//! Ids that have faded out and that no pass has seen for [`FORGET_AFTER_NS`] (1 s) are forgotten, so memory is bounded
//! by the labels seen in the last second. Until then an id remembers its variant, so a label that comes back (its
//! tile shown again) returns to the same anchor.
//!
//! # What the caller does
//!
//! - **When a tile's symbols arrive**: [`CrossTileIndex::add_tile`] (one index per map, for all its sources) and keep
//!   the ids with the tile's symbols; when a tile stops being drawn, [`CrossTileIndex::remove_tile`].
//! - **Each placement pass** (at most every 100 ms while the camera moves, once when it stops, and when tiles arrive):
//!   project every symbol of every drawn tile to the screen (boxes for each text variant, or circles along the
//!   projected line, and the icon box, all with their padding), sort them as above and call [`Placement::place`].
//!   [`Placement::results`] has the decision for each candidate, in order.
//! - **Every frame**: draw each symbol that isn't a duplicate with [`Placement::opacity`] (skip it when both are 0),
//!   its text at [`Placement::variant`], and keep drawing frames while [`Placement::is_fading`].

mod cross_tile;
mod grid;

pub use cross_tile::{CrossTileIndex, MATCH_DISTANCE_PX, TileSymbol};
pub use grid::{CollisionBox, CollisionCircle, CollisionGrid, DEFAULT_CELL_SIZE};
use rustc_hash::FxHashMap;

/// How long a fade from fully hidden to fully shown (or back) takes: 200 ms (docs/PLAN.md §4.6).
pub const FADE_DURATION_NS: u64 = 200_000_000;

/// How far beyond the viewport, in logical px, symbols are still placed. Labels in the margin are ready before they
/// scroll in (a pan of 1,000 px/s covers it in one 100 ms placement interval) and block labels inside that would
/// overlap them. MapLibre GL uses the same 100 px.
pub const DEFAULT_MARGIN: f32 = 100.0;

/// An id that has faded out is forgotten once no pass has seen it for this long: 1 s.
pub const FORGET_AFTER_NS: u64 = 1_000_000_000;

/// Where a symbol's text collides on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape<'a> {
    /// One box per variant (variable anchors, tried in order; a single-anchor label has one). The first variant that
    /// fits is placed, but the variant placed last time is tried first, so labels don't jump between anchors.
    Boxes(&'a [CollisionBox]),
    /// A line label: every circle must fit, and at least one must be in range.
    Circles(&'a [CollisionCircle]),
}

/// One symbol to place. Candidates go to [`Placement::place`] in priority order (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candidate<'a> {
    /// Cross-tile id (see [`CrossTileIndex`]): state such as opacity and variant is kept per id.
    pub id: u32,
    /// Where the text collides, if the symbol has text.
    pub text: Option<Shape<'a>>,
    /// Where the icon collides, if it has one. Icons sit at the anchor; variable anchors move only the text.
    pub icon: Option<CollisionBox>,
    /// Placed even if it collides (still blocks others unless `ignore_placement`).
    pub allow_overlap: bool,
    /// Doesn't block others.
    pub ignore_placement: bool,
    /// With text and icon: if the text doesn't fit, show the icon alone.
    pub optional: bool,
}

impl<'a> Candidate<'a> {
    /// A candidate with nothing to place yet and every flag off.
    pub const fn new(id: u32) -> Self {
        Self { id, text: None, icon: None, allow_overlap: false, ignore_placement: false, optional: false }
    }

    /// The candidate with this text.
    pub const fn with_text(self, text: Shape<'a>) -> Self {
        Self { text: Some(text), ..self }
    }

    /// The candidate with this icon.
    pub const fn with_icon(self, icon: CollisionBox) -> Self {
        Self { icon: Some(icon), ..self }
    }
}

/// How opaque a symbol's text and icon are at some instant, 0 to 1.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SymbolOpacity {
    /// The text's opacity.
    pub text: f32,
    /// The icon's opacity.
    pub icon: f32,
}

impl SymbolOpacity {
    /// Nothing shows.
    pub const HIDDEN: Self = Self { text: 0.0, icon: 0.0 };

    /// Whether nothing shows.
    pub fn is_hidden(&self) -> bool {
        self.text == 0.0 && self.icon == 0.0
    }
}

/// What a pass decided for one candidate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SymbolPlacement {
    /// The text is placed: its opacity moves toward 1 (else toward 0).
    pub text: bool,
    /// The icon is placed.
    pub icon: bool,
    /// For text with [boxes](Shape::Boxes): the variant to draw it at. The one placed if the text is placed, else the
    /// one it was last placed at (to fade out where it was), if that is still a variant.
    pub variant: Option<usize>,
    /// Every shape of the symbol was entirely outside the viewport, so its opacity jumped to its target.
    pub offscreen: bool,
    /// An earlier candidate of this pass had the same id: this one is nothing (not placed, blocks nothing) and must not
    /// be drawn.
    pub duplicate: bool,
}

/// No variant remembered.
const NO_VARIANT: u32 = u32::MAX;

/// What placement remembers about an id between passes.
#[derive(Clone, Copy, Debug)]
struct SymbolState {
    /// The text's and icon's opacities at the last pass ([`Placement::pass_ns`]).
    text: f32,
    icon: f32,
    /// The text variant last placed, or [`NO_VARIANT`].
    variant: u32,
    /// The targets the last pass set.
    text_placed: bool,
    icon_placed: bool,
    /// The pass since which the symbol has been placed (text or icon) without a break; 0 while it isn't.
    placed_since: u64,
    /// The last pass that saw the id (0: none yet), and its time.
    seen_pass: u64,
    seen_ns: u64,
}

impl SymbolState {
    const NEW: Self = Self {
        text: 0.0,
        icon: 0.0,
        variant: NO_VARIANT,
        text_placed: false,
        icon_placed: false,
        placed_since: 0,
        seen_pass: 0,
        seen_ns: 0,
    };

    /// Moves both opacities `step` (a fraction of a whole fade) toward their targets.
    fn advance(&mut self, step: f64) {
        self.text = toward(self.text, self.text_placed, step);
        self.icon = toward(self.icon, self.icon_placed, step);
    }

    /// Records pass `pass`'s decision.
    fn decide(&mut self, text: bool, icon: bool, variant: Option<usize>, pass: u64) {
        let was_placed = self.text_placed || self.icon_placed;
        self.text_placed = text;
        self.icon_placed = icon;
        if text && let Some(variant) = variant {
            self.variant = u32::try_from(variant).unwrap_or(NO_VARIANT);
        }
        if !(text || icon) {
            self.placed_since = 0;
        } else if !was_placed {
            self.placed_since = pass;
        }
    }

    /// Jumps both opacities to their targets.
    fn snap(&mut self) {
        self.text = if self.text_placed { 1.0 } else { 0.0 };
        self.icon = if self.icon_placed { 1.0 } else { 0.0 };
    }

    /// Hidden, with nothing on its way in.
    fn is_hidden(&self) -> bool {
        !self.text_placed && !self.icon_placed && self.text == 0.0 && self.icon == 0.0
    }

    /// How long until both opacities reach their targets. One nanosecond of slack makes sure the opacity computed at
    /// the end is exactly the target, whatever the rounding.
    fn remaining_ns(&self) -> u64 {
        let text = if self.text_placed { 1.0 - self.text } else { self.text };
        let icon = if self.icon_placed { 1.0 - self.icon } else { self.icon };
        let rest = f64::from(text.max(icon));
        if rest > 0.0 { (rest * FADE_DURATION_NS as f64).ceil() as u64 + 1 } else { 0 }
    }

    fn variant(&self) -> Option<usize> {
        (self.variant != NO_VARIANT).then_some(self.variant as usize)
    }
}

/// Every id's state, dense: the states in a vector, in the order their ids were first seen, and a small index from id
/// to slot. A pass over candidates in a stable order then walks the vector mostly forward and mostly finds each id at
/// a guessed slot without hashing, and the sweep over ids a pass didn't see is a linear scan.
#[derive(Clone, Debug, Default)]
struct States {
    slots: Vec<(u32, SymbolState)>,
    index: FxHashMap<u32, u32>,
}

impl States {
    fn get(&self, id: u32) -> Option<&SymbolState> {
        self.index.get(&id).map(|&slot| &self.slots[slot as usize].1)
    }

    /// The id's slot, a new one if it has none. `guesses` are tried before the index: a pass over candidates in the
    /// same order as the last one finds each id where it was (or right after the previous candidate's slot).
    fn slot(&mut self, id: u32, guesses: [u32; 2]) -> u32 {
        for guess in guesses {
            if self.slots.get(guess as usize).is_some_and(|(slot_id, _)| *slot_id == id) {
                return guess;
            }
        }
        let Self { slots, index } = self;
        *index.entry(id).or_insert_with(|| {
            slots.push((id, SymbolState::NEW));
            (slots.len() - 1) as u32
        })
    }

    /// Keeps the states for which `keep` (which may change them) returns true.
    fn retain(&mut self, mut keep: impl FnMut(&mut SymbolState) -> bool) {
        let mut i = 0;
        while i < self.slots.len() {
            if keep(&mut self.slots[i].1) {
                i += 1;
                continue;
            }
            let (id, _) = self.slots.swap_remove(i);
            self.index.remove(&id);
            if let Some(&(moved, _)) = self.slots.get(i) {
                self.index.insert(moved, i as u32);
            }
        }
    }

    fn len(&self) -> usize {
        self.slots.len()
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.index.clear();
    }
}

/// The opacity `step` (a fraction of a whole fade) after `from`, moving toward 1 if `up`, else toward 0.
fn toward(from: f32, up: bool, step: f64) -> f32 {
    let from = f64::from(from);
    (if up { (from + step).min(1.0) } else { (from - step).max(0.0) }) as f32
}

/// The fraction of a whole fade between two instants (0 if time went backwards, at most 1).
fn fade_step(since_ns: u64, now_ns: u64) -> f64 {
    (now_ns.saturating_sub(since_ns) as f64 / FADE_DURATION_NS as f64).min(1.0)
}

/// Label placement across passes (see the module docs).
#[derive(Clone, Debug)]
pub struct Placement {
    grid: CollisionGrid,
    margin: f32,
    states: States,
    results: Vec<SymbolPlacement>,
    /// Candidates of the pass whose (optional) text is tried after all the others.
    deferred: Vec<usize>,
    /// Each candidate's state slot in the last pass, by position: the first guess for the same position this pass.
    hints: Vec<u32>,
    /// The number of the last pass (0 before the first).
    pass: u64,
    /// When the last pass ran: every state's opacities are as of this instant.
    pass_ns: u64,
    /// When the last fade ends.
    fade_until_ns: u64,
}

impl Default for Placement {
    fn default() -> Self {
        Self::new()
    }
}

impl Placement {
    /// No state yet, [`DEFAULT_MARGIN`] and [`DEFAULT_CELL_SIZE`].
    pub fn new() -> Self {
        Self {
            grid: CollisionGrid::new(DEFAULT_CELL_SIZE),
            margin: DEFAULT_MARGIN,
            states: States::default(),
            results: Vec::new(),
            deferred: Vec::new(),
            hints: Vec::new(),
            pass: 0,
            pass_ns: 0,
            fade_until_ns: 0,
        }
    }

    /// Sets how far beyond the viewport symbols are placed, in logical px (not negative; 0 if not finite). A
    /// runtime that knows a fling's speed can widen it so labels are ready before they scroll in.
    pub fn set_margin(&mut self, margin: f32) {
        self.margin = if margin.is_finite() { margin.max(0.0) } else { 0.0 };
    }

    /// How far beyond the viewport symbols are placed.
    pub fn margin(&self) -> f32 {
        self.margin
    }

    /// Sets the collision grid's cell size in logical px, for measurements; [`DEFAULT_CELL_SIZE`] was chosen by them.
    pub fn set_cell_size(&mut self, cell_size: f32) {
        self.grid = CollisionGrid::new(cell_size);
    }

    /// One placement pass over `candidates`, highest priority first (see the module docs for the order), on a
    /// viewport of `viewport` logical px (width, height) at `now_ns` (the frame clock, in ns). Candidates' shapes are
    /// in screen space: logical px, origin top-left, y down.
    pub fn place(&mut self, candidates: &[Candidate<'_>], viewport: [f32; 2], now_ns: u64) {
        let screen = viewport.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
        let m = self.margin;
        let area = CollisionBox::new([-m, -m], [screen[0] + m, screen[1] + m]);
        self.grid.reset(area);
        self.results.clear();
        self.results.reserve(candidates.len());
        self.deferred.clear();
        self.pass += 1;
        let (pass, step) = (self.pass, fade_step(self.pass_ns, now_ns));

        self.hints.resize(candidates.len(), u32::MAX);
        let Self { grid, states, results, deferred, hints, .. } = self;
        let mut last_slot = u32::MAX;
        for (index, c) in candidates.iter().enumerate() {
            let slot = states.slot(c.id, [hints[index], last_slot.wrapping_add(1)]);
            (hints[index], last_slot) = (slot, slot);
            let state = &mut states.slots[slot as usize].1;
            if state.seen_pass == pass {
                results.push(SymbolPlacement { duplicate: true, ..SymbolPlacement::default() });
                continue;
            }
            state.advance(step);
            state.seen_pass = pass;
            state.seen_ns = now_ns;
            let previous = state.variant();
            let footprint = Footprint::of(c);
            let (text, icon, variant, offscreen, defer) = if footprint.finite && !touches(&footprint.bounds, &area) {
                // Every shape is beyond the margin (so off screen too): nothing to test.
                let variant = match c.text {
                    Some(Shape::Boxes(boxes)) => previous.filter(|&v| v < boxes.len()),
                    _ => None,
                };
                (false, false, variant, true, false)
            } else {
                // The icon was shown alone last pass: its text competes as a newcomer, after everything else.
                let defer =
                    c.optional && c.icon.is_some() && c.text.is_some() && state.icon_placed && !state.text_placed;
                let (text, icon, variant) = place_one(grid, &area, c, previous, defer, footprint.finite);
                let offscreen = (footprint.finite && outside(&footprint.bounds, screen)) || is_offscreen(c, screen);
                (text, icon, variant, offscreen, defer)
            };
            state.decide(text, icon, variant, pass);
            if defer {
                deferred.push(index);
            } else if offscreen {
                state.snap();
            }
            results.push(SymbolPlacement { text, icon, variant, offscreen, duplicate: false });
        }
        for &index in deferred.iter() {
            let (c, result) = (&candidates[index], &mut results[index]);
            let state = &mut states.slots[hints[index] as usize].1;
            if let (true, Some(text), Some(icon)) = (result.icon, c.text, c.icon) {
                // The text is tested against everything but its own icon, as when text and icon are decided together.
                let lifted = !c.ignore_placement && grid.remove_box(&icon);
                let fitted = fit_text(grid, &area, c, state.variant(), false);
                if lifted {
                    grid.insert_box(&icon);
                }
                if let Some((true, variant)) = fitted {
                    if !c.ignore_placement {
                        insert_text(grid, text, variant);
                    }
                    result.text = true;
                    result.variant = variant;
                    state.decide(true, true, variant, pass);
                }
            }
            if result.offscreen {
                state.snap();
            }
        }

        // Ids this pass didn't see fade out, and are forgotten once hidden and unseen for a while.
        let mut fade_until_ns = now_ns;
        states.retain(|state| {
            if state.seen_pass != pass {
                state.advance(step);
                state.decide(false, false, None, pass);
                if state.is_hidden() && now_ns.saturating_sub(state.seen_ns) >= FORGET_AFTER_NS {
                    return false;
                }
            }
            fade_until_ns = fade_until_ns.max(now_ns.saturating_add(state.remaining_ns()));
            true
        });
        self.pass_ns = now_ns;
        self.fade_until_ns = fade_until_ns;
    }

    /// What the last pass decided for each of its candidates, in their order.
    pub fn results(&self) -> &[SymbolPlacement] {
        &self.results
    }

    /// How opaque the symbol is at `now_ns` (at or after the last pass). Unknown ids are hidden.
    pub fn opacity(&self, id: u32, now_ns: u64) -> SymbolOpacity {
        let step = fade_step(self.pass_ns, now_ns);
        self.states.get(id).map_or(SymbolOpacity::HIDDEN, |s| SymbolOpacity {
            text: toward(s.text, s.text_placed, step),
            icon: toward(s.icon, s.icon_placed, step),
        })
    }

    /// The text variant the symbol was last placed at: where to draw it, also while it fades out. `None` if its text
    /// was never placed or isn't [boxes](Shape::Boxes).
    pub fn variant(&self, id: u32) -> Option<usize> {
        self.states.get(id).and_then(SymbolState::variant)
    }

    /// Whether the last pass placed the symbol's text or icon.
    pub fn is_placed(&self, id: u32) -> bool {
        self.states.get(id).is_some_and(|s| s.text_placed || s.icon_placed)
    }

    /// The pass (counting from 1) since which the symbol has been placed without a break, or `None` if the last pass
    /// didn't place it: the third key of the priority order, smallest first and `None` last (see the module docs).
    pub fn placed_since(&self, id: u32) -> Option<u64> {
        self.states.get(id).map(|s| s.placed_since).filter(|&since| since != 0)
    }

    /// Whether any opacity is still moving at `now_ns`: keep drawing frames while it is.
    pub fn is_fading(&self, now_ns: u64) -> bool {
        now_ns < self.fade_until_ns
    }

    /// How many ids placement remembers.
    pub fn len(&self) -> usize {
        self.states.len()
    }

    /// Whether placement remembers nothing.
    pub fn is_empty(&self) -> bool {
        self.states.len() == 0
    }

    /// Forgets every id (after a style change, say): everything fades in afresh.
    pub fn clear(&mut self) {
        self.states.clear();
        self.results.clear();
        self.fade_until_ns = 0;
    }
}

/// Whether a box touches the area (closed), with finite coordinates.
fn in_range(b: &CollisionBox, area: &CollisionBox) -> bool {
    b.is_finite() && touches(b, area)
}

/// Whether two boxes touch or overlap (closed).
fn touches(b: &CollisionBox, area: &CollisionBox) -> bool {
    b.max[0] >= area.min[0] && b.min[0] <= area.max[0] && b.max[1] >= area.min[1] && b.min[1] <= area.max[1]
}

/// All of a candidate's shapes summed up in one pass: their union's bounds, and whether every coordinate is finite.
/// A candidate entirely beyond the margin is then dismissed without testing its shapes one by one (a street name has
/// up to 15 circles), and one with finite shapes needn't check each again.
struct Footprint {
    bounds: CollisionBox,
    finite: bool,
}

impl Footprint {
    fn of(c: &Candidate<'_>) -> Self {
        let mut bounds = CollisionBox::new([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
        let mut finite = true;
        let mut add = |b: &CollisionBox, ok: bool| {
            // `min` and `max` skip NaN; `finite` catches it.
            bounds.min = [bounds.min[0].min(b.min[0]), bounds.min[1].min(b.min[1])];
            bounds.max = [bounds.max[0].max(b.max[0]), bounds.max[1].max(b.max[1])];
            finite &= ok;
        };
        if let Some(icon) = &c.icon {
            add(icon, icon.is_finite());
        }
        match c.text {
            Some(Shape::Boxes(boxes)) => boxes.iter().for_each(|b| add(b, b.is_finite())),
            Some(Shape::Circles(circles)) => {
                circles.iter().for_each(|circle| add(&circle.bounds(), circle.is_finite()))
            }
            None => {}
        }
        Self { bounds, finite }
    }
}

/// Whether a box is entirely outside the screen `[0, width] × [0, height]` (touching the edge counts as outside).
fn outside(b: &CollisionBox, screen: [f32; 2]) -> bool {
    b.max[0] <= 0.0 || b.min[0] >= screen[0] || b.max[1] <= 0.0 || b.min[1] >= screen[1]
}

/// Whether every shape of the candidate (every text variant, circle and the icon) is entirely off screen.
fn is_offscreen(c: &Candidate<'_>, screen: [f32; 2]) -> bool {
    c.icon.is_none_or(|b| outside(&b, screen))
        && match c.text {
            None => true,
            Some(Shape::Boxes(boxes)) => boxes.iter().all(|b| outside(b, screen)),
            Some(Shape::Circles(circles)) => circles.iter().all(|circle| outside(&circle.bounds(), screen)),
        }
}

/// Places one candidate against what the grid holds and inserts what's placed. `previous`: the variant it was last
/// placed at. With `defer_text`, only the icon is decided (the text is left unplaced, for [`fit_text`] later).
/// `finite`: every coordinate is known to be finite. Returns (text placed, icon placed, variant: the one placed, or
/// the previous one if the text isn't).
fn place_one(
    grid: &mut CollisionGrid,
    area: &CollisionBox,
    c: &Candidate<'_>,
    previous: Option<usize>,
    defer_text: bool,
    finite: bool,
) -> (bool, bool, Option<usize>) {
    let icon_fits = c.icon.map(|icon| in_range(&icon, area) && (c.allow_overlap || !grid.hits_finite_box(&icon)));
    // Text is tested only if its icon (if any) fits: it can't show without it.
    let text_fits = if defer_text || icon_fits == Some(false) {
        c.text.map(|_| (false, None))
    } else {
        fit_text(grid, area, c, previous, finite)
    };
    let (text, icon) = match (text_fits.map(|(fits, _)| fits), icon_fits) {
        (Some(text), Some(icon)) if c.optional => (text && icon, icon),
        (Some(text), Some(icon)) => (text && icon, text && icon),
        (Some(text), None) => (text, false),
        (None, Some(icon)) => (false, icon),
        (None, None) => (false, false),
    };
    let fitted = text_fits.and_then(|(_, variant)| variant);
    if !c.ignore_placement {
        if let (true, Some(shape)) = (text, c.text) {
            insert_text(grid, shape, fitted);
        }
        if let (true, Some(b)) = (icon, &c.icon) {
            grid.insert_box(b);
        }
    }
    let variant = match c.text {
        Some(Shape::Boxes(boxes)) if !text => previous.filter(|&v| v < boxes.len()),
        _ if text => fitted,
        _ => None,
    };
    (text, icon, variant)
}

/// Whether the candidate's text fits (ignoring its icon), and at which variant. `None` if it has no text. `finite`:
/// every coordinate is known to be finite.
fn fit_text(
    grid: &CollisionGrid,
    area: &CollisionBox,
    c: &Candidate<'_>,
    previous: Option<usize>,
    finite: bool,
) -> Option<(bool, Option<usize>)> {
    Some(match c.text? {
        Shape::Boxes(boxes) => {
            let variant = choose_variant(grid, area, boxes, previous, c.allow_overlap);
            (variant.is_some(), variant)
        }
        Shape::Circles(circles) => {
            let fits = (finite || circles.iter().all(CollisionCircle::is_finite))
                && circles.iter().any(|circle| touches(&circle.bounds(), area))
                && (c.allow_overlap || !circles.iter().any(|circle| grid.hits_finite_circle(circle)));
            (fits, None)
        }
    })
}

/// Inserts placed text: the variant's box, or every circle.
fn insert_text(grid: &mut CollisionGrid, text: Shape<'_>, variant: Option<usize>) {
    match text {
        Shape::Boxes(boxes) => {
            if let Some(b) = variant.and_then(|v| boxes.get(v)) {
                grid.insert_box(b);
            }
        }
        Shape::Circles(circles) => circles.iter().for_each(|circle| grid.insert_circle(circle)),
    }
}

/// The text variant to place: the previous one if it fits, else the first that does. With `allow_overlap`, the first
/// in range (trying the previous one first) when none fits. `None` if nothing can be placed.
fn choose_variant(
    grid: &CollisionGrid,
    area: &CollisionBox,
    boxes: &[CollisionBox],
    previous: Option<usize>,
    allow_overlap: bool,
) -> Option<usize> {
    let previous = previous.filter(|&v| v < boxes.len());
    let order = previous.into_iter().chain((0..boxes.len()).filter(|&v| Some(v) != previous));
    let mut overlapping = None;
    for v in order {
        let b = &boxes[v];
        if !in_range(b, area) {
            continue;
        }
        if !grid.hits_finite_box(b) {
            return Some(v);
        }
        if allow_overlap && overlapping.is_none() {
            overlapping = Some(v);
        }
    }
    overlapping
}
