//! Label placement: which symbols show, where variable-anchor text goes, and how labels fade in and out.
//!
//! Runs on the GPU thread, in three parts:
//!
//! - [`CrossTileIndex`] gives every label a **cross-tile id** that survives tile changes: the same label in a parent
//!   tile and its children, or in a rebuilt tile, gets the same id, so its state carries over and a zoom never
//!   re-fades it. It is updated as tiles are added and removed.
//! - [`CollisionGrid`] answers "does this shape hit anything placed so far?" within one pass.
//! - [`Placement`] runs **passes**: given every symbol projected to the screen, in priority order, it decides which
//!   ones are placed (collision-free) and which are shown, and keeps each id's state (opacity, text variant) from pass
//!   to pass. Between passes it answers opacity queries for every frame.
//!
//! # A pass
//!
//! Greedy, in the caller's order, except that [obstacles](Candidate::obstacle) go first, then candidates
//! [committed](SymbolPlacement::committed) to (shown lately, see [below](#what-is-shown)). Each [`Candidate`] is tested
//! against the shapes placed before it: its icon box, then
//! its text (each variable-anchor box in turn, or every circle of a line label). What fits is placed, and its shapes
//! go into the grid as obstacles for everything after it. A shape must also be **in range**, touching the viewport or
//! the margin around it ([`DEFAULT_MARGIN`]): labels just off screen are placed (and block others), so they're ready
//! when they scroll in, and labels crossing the edge collide with those inside.
//!
//! - Text and icon go together: if either doesn't fit, neither is placed. [`optional`](Candidate::optional) text may
//!   drop out alone, leaving the icon. Text is never placed without its icon.
//! - [`allow_overlap`](Candidate::allow_overlap): placed whenever in range, whatever it hits; it still blocks what
//!   comes after. [`ignore_placement`](Candidate::ignore_placement): never blocks anything.
//! - Variable anchors: the first variant that fits is placed, but the variant placed last time is tried first, so a
//!   label doesn't hop between anchors while its old spot is still free.
//! - Optional text that the last pass hid (its icon shown alone) is tried after every candidate, as a newcomer would
//!   be: getting its text back never displaces a label that is on screen.
//!
//! A label hidden in one pass is often hidden by the same label in the next. Each id remembers the symbol whose shape
//! hid it, and the next pass first tests against that symbol's placed shapes, with the grid's own tests: a hit there is
//! a hit in the grid, so the label is hidden without a query, and a miss falls back to the query. This saves work and
//! never changes a decision; on the benchmark scene it cut a steady pass by about a fifth (fastest of 3,000: 375 µs
//! before, 305 µs after, on the development laptop).
//!
//! A pass is a pure function of the candidates, their order and the state left by earlier passes: the same inputs
//! always give the same result. Where the per-id state is stored (its slot, the hash map indexing it) and which
//! blocker it remembers depend on the history, but nothing decided depends on that.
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
//! 4. **something fixed about the label**, so ties never depend on tile order, load order or hash order. The runtime
//!    uses the feature's order in its tile, then a hash of what the label shows and where. The id would do for tiles
//!    that are all there at once, but ids count up as tiles come, so with tiles loading it ranks labels by arrival.
//!
//! What must always win (markers, the location puck, overlays) is marked [`obstacle`](Candidate::obstacle), usually
//! with `allow_overlap`. Placement itself takes obstacles first, then moves the candidates it is committed to ahead of
//! all others, keeping the order within each group.
//!
//! The same id may appear more than once in a pass: a label in a fallback parent and in its child, both drawn while the
//! child loads. The first occurrence is the symbol; the others are marked
//! [`duplicate`](SymbolPlacement::duplicate), are never drawn and block nothing. Put the instance from the tile you'd
//! rather draw first.
//!
//! # What is shown
//!
//! Each part of a symbol (text, icon) is **placed** or not: the collision decision of the last pass, above. What the
//! user sees follows a second target, whether the part is **shown** ([`Placement::shown`]): its opacity moves
//! linearly toward it at a constant rate, taking [`FADE_DURATION_NS`] (200 ms) from 0 to 1, and reverses mid-fade if
//! the target changes. [`Placement::opacity`] computes it for any instant from the opacity at the last pass, so frames
//! between passes need no work.
//!
//! Shown follows placed, with these rules. They exist because while the camera zooms or rotates, passes run every
//! frame, and correct decisions still change quickly: a low-priority label fits for a frame or two until a
//! higher-priority one becomes placeable and displaces it. Shown the moment it's placed, it would blink.
//!
//! 1. **Delay.** A part that isn't shown becomes shown once it has been placed without a break for
//!    [`SHOW_DELAY_NS`] (150 ms), measured from the pass that placed it (the switch happens at that instant, between
//!    passes too). A placement shorter than that is never seen. Collision doesn't wait: the part is placed, blocks what
//!    comes after it and gets its [`placed_since`](Placement::placed_since) from the start.
//! 2. **Resume.** A part still fading out (opacity above 0) that is placed again is shown again at once, so a quick
//!    hide and re-place is a small dip, not a 150 ms gap.
//! 3. **Hold.** A shown part that loses its placement stays shown as long as it overlaps no shown part. After the
//!    placed parts' targets are set, the shown parts that lost their placement are tested, in the pass's order,
//!    against every shown shape (the text at its last variant); each one that fits stays shown and becomes an obstacle
//!    for the rest, the others are hidden. If it overlaps placed parts still waiting out their delay, it stays shown
//!    only until the first of them is shown: the two cross-fade then, even with no pass at that instant. A newcomer
//!    that loses its place during its delay never makes a shown label dip. Held parts stay out of placement (they block
//!    no candidate). `allow_overlap` parts are held without the test, and `ignore_placement` ones never obstruct.
//!    Text is held only while its icon (if any) is shown, and text and icon of a non-optional symbol only together.
//! 4. **Commitment.** A candidate with a part that became shown (by rule 1 or 2) less than [`MIN_SHOWN_NS`] (500 ms)
//!    ago is placed before every other candidate (see [`SymbolPlacement::committed`]). This stops chains where a label
//!    is seen for 200 ms and then displaced by a higher-priority one.
//! 5. **Off screen.** A symbol entirely off screen when a pass decides it jumps straight to its targets, shown if
//!    placed, with no delay, hold or commitment: nobody sees the jump, and a label panned or flung into view arrives
//!    fully drawn. (MapLibre does this only for an id's first placement, its `skipFade`; doing it for every off-screen
//!    decision also covers labels hidden, or placed again, while off screen.)
//!
//! Text is never shown without its icon. And at any instant, from one pass to the next, shown shapes never overlap
//! (bar `allow_overlap` and `ignore_placement` ones): placed shapes don't, and a held one yields before anything it
//! overlaps is shown.
//!
//! Ids missing from a pass fade out. Ids that have faded out and that no pass has seen for [`FORGET_AFTER_NS`] (1 s)
//! are forgotten, so memory is bounded by the labels seen in the last second. Until then an id remembers its variant,
//! so a label that comes back (its tile shown again) returns to the same anchor.
//!
//! # What the caller does
//!
//! - **When a tile's symbols arrive**: [`CrossTileIndex::add_tile`] (one index per map, for all its sources) and keep
//!   the ids with the tile's symbols; when a tile stops being drawn, [`CrossTileIndex::remove_tile`].
//! - **Each placement pass** (every frame while the camera zooms, rotates or tilts, so labels can't overlap between
//!   passes; at most every 100 ms while it only pans; once when it stops; and when tiles arrive): project every symbol
//!   of every drawn tile to the screen (boxes for each text variant, or circles along the projected line, and the icon
//!   box, all with their padding), sort them as above and call [`Placement::place`]. [`Placement::results`] has the
//!   decision for each candidate, in order.
//! - **Every frame**: draw each symbol that isn't a duplicate with [`Placement::opacity`] (skip it when both are 0),
//!   its text at [`Placement::variant`], and keep drawing frames while [`Placement::is_fading`] (which includes parts
//!   waiting out the delay, and holds that end at a known instant).

mod cross_tile;
mod grid;

pub use cross_tile::{CrossTileIndex, MATCH_DISTANCE_PX, TileSymbol};
use grid::NO_OWNER;
pub use grid::{CollisionBox, CollisionCircle, CollisionGrid, DEFAULT_CELL_SIZE};
use rustc_hash::FxHashMap;

/// How long a fade from fully hidden to fully shown (or back) takes: 200 ms (docs/PLAN.md §4.6).
pub const FADE_DURATION_NS: u64 = 200_000_000;

/// How long a part that isn't shown must stay placed before it is shown: 150 ms (rule 1 in the module docs).
pub const SHOW_DELAY_NS: u64 = 150_000_000;

/// For how long after a part became shown its symbol is placed before all others: 500 ms (rule 4 in the module docs).
pub const MIN_SHOWN_NS: u64 = 500_000_000;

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
    /// Placed before every other candidate, even those committed to (in the caller's order among obstacles): what
    /// labels must always make way for, such as markers and the location puck. Usually with `allow_overlap`.
    pub obstacle: bool,
}

impl<'a> Candidate<'a> {
    /// A candidate with nothing to place yet and every flag off.
    pub const fn new(id: u32) -> Self {
        Self {
            id,
            text: None,
            icon: None,
            allow_overlap: false,
            ignore_placement: false,
            optional: false,
            obstacle: false,
        }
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

/// Whether a symbol's text and icon are shown at some instant: the display targets their opacities move toward, as
/// opposed to what is placed for collision (see the module docs, and [`Placement::shown`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SymbolShown {
    /// The text's opacity moves toward 1 (else toward 0).
    pub text: bool,
    /// The icon's opacity moves toward 1 (else toward 0).
    pub icon: bool,
}

/// What a pass decided for one candidate: what is placed, for collision. What is shown follows from it (see the
/// module docs, and [`Placement::shown`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SymbolPlacement {
    /// The text is placed: it blocks what comes after it.
    pub text: bool,
    /// The icon is placed.
    pub icon: bool,
    /// For text with [boxes](Shape::Boxes): the variant to draw it at. The one placed if the text is placed, else the
    /// one it was last placed at (to fade out, or be held, where it was), if that is still a variant.
    pub variant: Option<usize>,
    /// Every shape of the symbol was entirely outside the viewport, so its opacity jumped to its target.
    pub offscreen: bool,
    /// An earlier candidate of this pass had the same id: this one is nothing (not placed, blocks nothing) and must not
    /// be drawn.
    pub duplicate: bool,
    /// The symbol had a part that became shown less than [`MIN_SHOWN_NS`] ago, so the pass placed it before every
    /// candidate that hadn't (rule 4 in the module docs); among themselves, both groups keep the caller's order.
    pub committed: bool,
}

/// No variant remembered.
const NO_VARIANT: u32 = u32::MAX;

/// [`Blocker::hit`]: the symbol's icon was hit.
const HIT_ICON: u32 = u32::MAX;
/// [`Blocker::hit`]: the symbol's text, a single box, was hit.
const HIT_TEXT: u32 = u32::MAX - 1;

/// What hid a symbol last time: the symbol whose shape its own shape hit. Labels hidden in one pass are often hidden by
/// the same label in the next, so a pass first tests the shape against that label's shapes, if it's placed already:
/// a hit there is a hit in the grid, and saves the query.
#[derive(Clone, Copy, Debug)]
struct Blocker {
    /// The blocking symbol's id, and its slot (a guess: slots move when ids are forgotten), or `u32::MAX`: none.
    id: u32,
    slot: u32,
    /// Which shape of the hidden symbol was hit: [`HIT_ICON`], [`HIT_TEXT`], or the index of a circle.
    hit: u32,
}

impl Blocker {
    const NONE: Self = Self { id: 0, slot: u32::MAX, hit: 0 };
}

/// What placement remembers about an id between passes.
#[derive(Clone, Copy, Debug)]
struct SymbolState {
    /// The text's and icon's opacities at the last pass ([`Placement::pass_ns`]).
    text: f32,
    icon: f32,
    /// The text variant last placed, or [`NO_VARIANT`].
    variant: u32,
    /// What the last pass placed.
    text_placed: bool,
    icon_placed: bool,
    /// When the text and the icon are shown.
    text_shown: Window,
    icon_shown: Window,
    /// Its candidate index in the last pass that saw it.
    index: u32,
    /// What hid it in the last pass, if a single symbol did.
    blocker: Blocker,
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
        text_shown: Window::NEVER,
        icon_shown: Window::NEVER,
        index: 0,
        blocker: Blocker::NONE,
        placed_since: 0,
        seen_pass: 0,
        seen_ns: 0,
    };

    /// Moves both opacities from `from_ns` to `to_ns`, `step` being the fraction of a whole fade between the two.
    fn advance(&mut self, step: f64, from_ns: u64, to_ns: u64) {
        self.text = opacity_at(self.text, self.text_shown, step, from_ns, to_ns);
        self.icon = opacity_at(self.icon, self.icon_shown, step, from_ns, to_ns);
    }

    /// Records pass `pass`'s decision: what is placed, and where the text is.
    fn decide(&mut self, text: bool, icon: bool, variant: Option<usize>, pass: u64) {
        let was_placed = self.is_placed();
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

    /// Sets when the parts are shown after the pass at `now_ns` decided what is placed, by rules 1, 2 and 5 of the
    /// module docs (`delayed_ns`: when a part placed now would be shown after the delay; the opacities must be as of
    /// `now_ns`). Raises `latest` to the instant a part is newly shown from. Returns whether a part is shown but no
    /// longer placed, for rule 3 to decide once every placed part's window is known.
    fn show(&mut self, offscreen: bool, now_ns: u64, delayed_ns: u64, latest: &mut u64) -> bool {
        let (placed, clock) = ((self.text_placed, self.icon_placed), (offscreen, now_ns, delayed_ns));
        let text = show_part(&mut self.text, &mut self.text_shown, placed.0, clock, latest);
        let icon = show_part(&mut self.icon, &mut self.icon_shown, placed.1, clock, latest);
        // Text is never shown before its icon (held text is left to rule 3, which checks the same).
        if self.text_placed && self.icon_placed && self.icon_shown.from > now_ns {
            self.text_shown.from = self.text_shown.from.max(self.icon_shown.from);
        }
        text || icon
    }

    /// Whether the pass at `now_ns` places this symbol before the others (rule 4 of the module docs).
    fn is_committed(&self, now_ns: u64) -> bool {
        let fresh = |w: Window| w.from != Window::JUMPED && w.shows(now_ns) && now_ns - w.from < MIN_SHOWN_NS;
        fresh(self.text_shown) || fresh(self.icon_shown)
    }

    fn is_placed(&self) -> bool {
        self.text_placed || self.icon_placed
    }

    /// Hidden, with nothing on its way in.
    fn is_hidden(&self) -> bool {
        self.text == 0.0 && self.icon == 0.0 && self.text_shown == Window::NEVER && self.icon_shown == Window::NEVER
    }

    /// When, at or after `now_ns` (the last pass's time), both opacities have reached their final targets.
    fn settles_ns(&self, now_ns: u64) -> u64 {
        settles_ns(self.text, self.text_shown, now_ns).max(settles_ns(self.icon, self.icon_shown, now_ns))
    }

    fn variant(&self) -> Option<usize> {
        (self.variant != NO_VARIANT).then_some(self.variant as usize)
    }
}

/// When a part is shown: from `from` (inclusive) until `until` (exclusive), in frame-clock ns. Its opacity moves toward
/// 1 inside, toward 0 outside. Always `from <= until`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Window {
    from: u64,
    until: u64,
}

impl Window {
    /// Not shown.
    const NEVER: Self = Self { from: u64::MAX, until: u64::MAX };
    /// [`from`](Self::from) of a part shown by an off-screen jump (rule 5): shown, but it doesn't commit.
    const JUMPED: u64 = 0;

    /// Shown from `from` on.
    const fn starting(from: u64) -> Self {
        Self { from, until: u64::MAX }
    }

    fn shows(&self, t: u64) -> bool {
        self.from <= t && t < self.until
    }

    /// Shown at `t`, or to be shown later without a new decision (a part waiting out the delay).
    fn is_open(&self, t: u64) -> bool {
        self.from != u64::MAX && t < self.until
    }
}

/// Sets one part's window (see [`SymbolState::show`]; `clock`: off screen, now, delayed); returns whether it waits
/// for rule 3.
fn show_part(opacity: &mut f32, w: &mut Window, placed: bool, clock: (bool, u64, u64), latest: &mut u64) -> bool {
    let (offscreen, now_ns, delayed_ns) = clock;
    if offscreen {
        // Rule 5: jump to the target.
        *opacity = if placed { 1.0 } else { 0.0 };
        *w = if placed { Window::starting(Window::JUMPED) } else { Window::NEVER };
        false
    } else if placed {
        // Shown, or waiting to be: carries on. Else shown at once if still fading out (rule 2), or after the delay.
        if !w.is_open(now_ns) {
            let from = if *opacity > 0.0 { now_ns } else { delayed_ns };
            *latest = (*latest).max(from);
            *w = Window::starting(from);
        } else {
            w.until = u64::MAX;
        }
        false
    } else if w.shows(now_ns) {
        true
    } else {
        *w = Window::NEVER;
        false
    }
}

/// A part's opacity at `to_ns`, from `from` at `from_ns` with the window `w`, `step` being the fraction of a whole fade
/// between the two instants: it moves toward the target in force at each moment.
fn opacity_at(from: f32, w: Window, step: f64, from_ns: u64, to_ns: u64) -> f32 {
    let inside = |t: u64| from_ns < t && t < to_ns;
    if !inside(w.from) && !inside(w.until) {
        return toward(from, w.shows(from_ns), step);
    }
    // The target changes within the interval: move piece by piece.
    let (mut opacity, mut t) = (from, from_ns);
    for edge in [w.from, w.until] {
        if inside(edge) {
            opacity = toward(opacity, w.shows(t), fade_step(t, edge));
            t = edge;
        }
    }
    toward(opacity, w.shows(t), fade_step(t, to_ns))
}

/// When a part's opacity, `from` at `now_ns` with the window `w`, reaches its final target. One nanosecond of slack
/// makes sure the opacity computed then is exactly the target, whatever the rounding.
fn settles_ns(from: f32, w: Window, now_ns: u64) -> u64 {
    let edge = |t: u64| t > now_ns && t != u64::MAX;
    if !edge(w.from) && !edge(w.until) && from == if w.shows(now_ns) { 1.0 } else { 0.0 } {
        // Settled already, as most parts are.
        return now_ns;
    }
    // The last change of target still to come (a window's end that is `u64::MAX` never comes).
    let last = [w.from, w.until].into_iter().filter(|&t| edge(t)).max().unwrap_or(now_ns);
    let opacity = f64::from(opacity_at(from, w, fade_step(now_ns, last), now_ns, last));
    let rest = if w.shows(last) { 1.0 - opacity } else { opacity };
    last.saturating_add(if rest > 0.0 { (rest * FADE_DURATION_NS as f64).ceil() as u64 + 1 } else { 0 })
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

    /// A blocker's slot and state, if this pass has decided it already.
    fn decided(&self, blocker: Blocker, pass: u64) -> Option<(u32, &SymbolState)> {
        if blocker.slot == u32::MAX {
            return None;
        }
        let slot = match self.slots.get(blocker.slot as usize) {
            Some((id, _)) if *id == blocker.id => blocker.slot,
            _ => *self.index.get(&blocker.id)?,
        };
        let state = &self.slots[slot as usize].1;
        (state.seen_pass == pass).then_some((slot, state))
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
    /// The candidates of the pass in the order it takes them: committed ones first.
    order: Vec<u32>,
    /// Candidates of the pass whose (optional) text is tried after all the others.
    deferred: Vec<usize>,
    /// Candidates of the pass with a part shown but no longer placed (rule 3 of the module docs).
    held: Vec<u32>,
    /// Each candidate's state slot in the last pass, by position: the first guess for the same position this pass.
    hints: Vec<u32>,
    /// The number of the last pass (0 before the first).
    pass: u64,
    /// When the last pass ran: every state's opacities are as of this instant.
    pass_ns: u64,
    /// When the last fade ends.
    fade_until_ns: u64,
    /// Until when a candidate may be committed to: [`MIN_SHOWN_NS`] after the latest instant a part was made shown
    /// from. Passes after it skip looking for committed candidates.
    commit_until_ns: u64,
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
            order: Vec::new(),
            deferred: Vec::new(),
            held: Vec::new(),
            hints: Vec::new(),
            pass: 0,
            pass_ns: 0,
            fade_until_ns: 0,
            commit_until_ns: 0,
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
        self.results.resize(candidates.len(), SymbolPlacement::default());
        self.order.clear();
        self.deferred.clear();
        self.held.clear();
        self.pass += 1;
        let (pass, step, last_ns) = (self.pass, fade_step(self.pass_ns, now_ns), self.pass_ns);
        let delayed_ns = now_ns.saturating_add(SHOW_DELAY_NS);

        self.hints.resize(candidates.len(), u32::MAX);
        let may_commit = now_ns < self.commit_until_ns;
        let mut latest_shown_ns = 0;
        let Self { grid, states, results, order, deferred, held, hints, .. } = self;
        // Obstacles go first, then the candidates committed to (rule 4), if any may be. Unless the caller's order is
        // already that, every candidate's state is found first.
        let reorder = may_commit || candidates.iter().skip_while(|c| c.obstacle).any(|c| c.obstacle);
        let mut last_slot = u32::MAX;
        if reorder {
            for (index, c) in candidates.iter().enumerate() {
                let slot = states.slot(c.id, [hints[index], last_slot.wrapping_add(1)]);
                (hints[index], last_slot) = (slot, slot);
                if may_commit && !c.obstacle && states.slots[slot as usize].1.is_committed(now_ns) {
                    results[index].committed = true;
                }
            }
            let all = 0..candidates.len() as u32;
            let (obstacle, committed) =
                (|i: u32| candidates[i as usize].obstacle, |i: u32| results[i as usize].committed);
            order.extend(all.clone().filter(|&i| obstacle(i)));
            order.extend(all.clone().filter(|&i| committed(i)));
            order.extend(all.filter(|&i| !obstacle(i) && !committed(i)));
        }

        for position in 0..candidates.len() {
            // In caller's order unless reordered (then `order` holds every candidate).
            let index = order.get(position).map_or(position, |&index| index as usize);
            let c = &candidates[index];
            let slot = if reorder {
                hints[index]
            } else {
                let slot = states.slot(c.id, [hints[index], last_slot.wrapping_add(1)]);
                (hints[index], last_slot) = (slot, slot);
                slot
            };
            let (seen_pass, blocker) = {
                let state = &states.slots[slot as usize].1;
                (state.seen_pass, state.blocker)
            };
            if seen_pass == pass {
                results[index].duplicate = true;
                continue;
            }
            let footprint = Footprint::of(c);
            let beyond = footprint.finite && !touches(&footprint.bounds, &area);
            // Hidden again by the symbol that hid it last pass, if that one is placed already?
            let blocked_again = if beyond || c.allow_overlap {
                None
            } else {
                states.decided(blocker, pass).and_then(|(blocker_slot, blocking)| {
                    let other = blocking.index as usize;
                    hit_again(c, blocker.hit, &candidates[other], &results[other])
                        .then_some(Blocker { slot: blocker_slot, ..blocker })
                })
            };

            let state = &mut states.slots[slot as usize].1;
            state.advance(step, last_ns, now_ns);
            state.seen_pass = pass;
            state.seen_ns = now_ns;
            state.index = index as u32;
            let previous = state.variant();
            let remembered = match c.text {
                Some(Shape::Boxes(boxes)) => previous.filter(|&v| v < boxes.len()),
                _ => None,
            };
            let (text, icon, variant, offscreen, defer) = if beyond {
                // Every shape is beyond the margin (so off screen too): nothing to test.
                (false, false, remembered, true, false)
            } else {
                let offscreen = (footprint.finite && outside(&footprint.bounds, screen)) || is_offscreen(c, screen);
                if let Some(blocker) = blocked_again {
                    state.blocker = blocker;
                    (false, false, remembered, offscreen, false)
                } else {
                    // The icon was shown alone last pass: its text competes as a newcomer, after everything else.
                    let defer =
                        c.optional && c.icon.is_some() && c.text.is_some() && state.icon_placed && !state.text_placed;
                    let (text, icon, variant, blocked_by) =
                        place_one(grid, &area, c, previous, defer, footprint.finite, index);
                    state.blocker = match blocked_by {
                        Some((by, hit)) if by != NO_OWNER => {
                            let other = (by >> 1) as usize;
                            Blocker { id: candidates[other].id, slot: hints[other], hit }
                        }
                        _ => Blocker::NONE,
                    };
                    (text, icon, variant, offscreen, defer)
                }
            };
            state.decide(text, icon, variant, pass);
            // What is shown follows (rules 1, 2 and 5); a part shown but no longer placed waits for rule 3, below.
            if defer {
                deferred.push(index);
            } else if state.show(offscreen, now_ns, delayed_ns, &mut latest_shown_ns) {
                held.push(index as u32);
            }
            let committed = results[index].committed;
            results[index] = SymbolPlacement { text, icon, variant, offscreen, duplicate: false, committed };
        }
        for &index in deferred.iter() {
            let (c, result) = (&candidates[index], &mut results[index]);
            let state = &mut states.slots[hints[index] as usize].1;
            if let (true, Some(text), Some(icon)) = (result.icon, c.text, c.icon) {
                // The text is tested against everything but its own icon, as when text and icon are decided together.
                let lifted = !c.ignore_placement && grid.remove_box(&icon);
                let fitted = fit_text(grid, &area, c, state.variant(), false);
                if lifted {
                    grid.insert_owned_box(&icon, owner(index, true));
                }
                if let Some(TextFit { fits: true, variant, .. }) = fitted {
                    if !c.ignore_placement {
                        insert_text(grid, text, variant, owner(index, false));
                    }
                    result.text = true;
                    result.variant = variant;
                    state.decide(true, true, variant, pass);
                }
            }
            if state.show(result.offscreen, now_ns, delayed_ns, &mut latest_shown_ns) {
                held.push(index as u32);
            }
        }

        // Rule 3, once every placed part's window is set: in the pass's order (committed first, then by index).
        held.sort_unstable_by_key(|&index| (!results[index as usize].committed, index));
        for &index in held.iter() {
            hold(grid, states, hints, &candidates[index as usize], index as usize, now_ns);
        }

        // Ids this pass didn't see fade out, and are forgotten once hidden and unseen for a while.
        let mut fade_until_ns = now_ns;
        states.retain(|state| {
            if state.seen_pass != pass {
                state.advance(step, last_ns, now_ns);
                state.decide(false, false, None, pass);
                (state.text_shown, state.icon_shown) = (Window::NEVER, Window::NEVER);
                if state.is_hidden() && now_ns.saturating_sub(state.seen_ns) >= FORGET_AFTER_NS {
                    return false;
                }
            }
            fade_until_ns = fade_until_ns.max(state.settles_ns(now_ns));
            true
        });
        self.pass_ns = now_ns;
        self.fade_until_ns = fade_until_ns;
        self.commit_until_ns = self.commit_until_ns.max(latest_shown_ns.saturating_add(MIN_SHOWN_NS));
    }

    /// What the last pass decided for each of its candidates, in their order.
    pub fn results(&self) -> &[SymbolPlacement] {
        &self.results
    }

    /// How opaque the symbol is at `now_ns` (at or after the last pass). Unknown ids are hidden.
    pub fn opacity(&self, id: u32, now_ns: u64) -> SymbolOpacity {
        let (from_ns, step) = (self.pass_ns, fade_step(self.pass_ns, now_ns));
        self.states.get(id).map_or(SymbolOpacity::HIDDEN, |s| SymbolOpacity {
            text: opacity_at(s.text, s.text_shown, step, from_ns, now_ns),
            icon: opacity_at(s.icon, s.icon_shown, step, from_ns, now_ns),
        })
    }

    /// Whether the symbol's text and icon are shown at `now_ns` (at or after the last pass, and before the next): the
    /// display targets their opacities move toward, after the delay, resume, hold and off-screen rules of the module
    /// docs. This is what the user sees, where [`results`](Self::results) and [`is_placed`](Self::is_placed) tell what
    /// is placed for collision. Unknown ids show nothing.
    pub fn shown(&self, id: u32, now_ns: u64) -> SymbolShown {
        self.states.get(id).map_or(SymbolShown::default(), |s| SymbolShown {
            text: s.text_shown.shows(now_ns),
            icon: s.icon_shown.shows(now_ns),
        })
    }

    /// The text variant the symbol was last placed at: where to draw it, also while it is held or fades out. `None` if
    /// its text was never placed or isn't [boxes](Shape::Boxes).
    pub fn variant(&self, id: u32) -> Option<usize> {
        self.states.get(id).and_then(SymbolState::variant)
    }

    /// Whether the last pass placed the symbol's text or icon.
    pub fn is_placed(&self, id: u32) -> bool {
        self.states.get(id).is_some_and(SymbolState::is_placed)
    }

    /// The pass (counting from 1) since which the symbol has been placed without a break, or `None` if the last pass
    /// didn't place it: the third key of the priority order, smallest first and `None` last (see the module docs).
    pub fn placed_since(&self, id: u32) -> Option<u64> {
        self.states.get(id).map(|s| s.placed_since).filter(|&since| since != 0)
    }

    /// Whether anything shown can still change at `now_ns` without a pass: an opacity still moving, a part waiting out
    /// its delay, or a hold ending when the part it yields to is shown. Keep drawing frames while it is. (A hold with no
    /// such end lasts until a pass changes it, so it doesn't count.)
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
        self.commit_until_ns = 0;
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

/// The grid owner of a shape a pass puts there: its candidate's index in the pass and which part (the lowest bit, set
/// for the icon). Passes have fewer than 2³¹ − 1 candidates, so it is never [`NO_OWNER`].
fn owner(index: usize, icon: bool) -> u32 {
    ((index as u32) << 1) | u32::from(icon)
}

/// Places one candidate (number `index` in the pass) against what the grid holds and inserts what's placed.
/// `previous`: the variant it was last placed at. With `defer_text`, only the icon is decided (the text is left
/// unplaced, for [`fit_text`] later). `finite`: every coordinate is known to be finite. Returns (text placed, icon
/// placed, variant: the one placed, or the previous one if the text isn't, and when nothing is placed because one
/// shape hit another symbol's: that shape's [`owner`] and which of this candidate's shapes hit it, for [`Blocker`]).
fn place_one(
    grid: &mut CollisionGrid,
    area: &CollisionBox,
    c: &Candidate<'_>,
    previous: Option<usize>,
    defer_text: bool,
    finite: bool,
    index: usize,
) -> (bool, bool, Option<usize>, Option<(u32, u32)>) {
    let mut blocked_by = None;
    let icon_fits = c.icon.map(|icon| {
        in_range(&icon, area)
            && (c.allow_overlap
                || match grid.finite_box_hit(&icon) {
                    Some(by) => {
                        blocked_by = Some((by, HIT_ICON));
                        false
                    }
                    None => true,
                })
    });
    // Text is tested only if its icon (if any) fits: it can't show without it.
    let text_fits = if defer_text || icon_fits == Some(false) {
        c.text.map(|_| TextFit { fits: false, variant: None, blocked_by: None })
    } else {
        fit_text(grid, area, c, previous, finite)
    };
    let (text, icon) = match (text_fits.map(|t| t.fits), icon_fits) {
        (Some(text), Some(icon)) if c.optional => (text && icon, icon),
        (Some(text), Some(icon)) => (text && icon, text && icon),
        (Some(text), None) => (text, false),
        (None, Some(icon)) => (false, icon),
        (None, None) => (false, false),
    };
    // A text hit hides the whole symbol unless an optional text leaves its icon.
    if blocked_by.is_none() && (c.icon.is_none() || !c.optional) {
        blocked_by = text_fits.and_then(|t| t.blocked_by);
    }
    let fitted = text_fits.and_then(|t| t.variant);
    if !c.ignore_placement {
        if let (true, Some(shape)) = (text, c.text) {
            insert_text(grid, shape, fitted, owner(index, false));
        }
        if let (true, Some(b)) = (icon, &c.icon) {
            grid.insert_owned_box(b, owner(index, true));
        }
    }
    let variant = match c.text {
        Some(Shape::Boxes(boxes)) if !text => previous.filter(|&v| v < boxes.len()),
        _ if text => fitted,
        _ => None,
    };
    (text, icon, variant, blocked_by.filter(|_| !text && !icon))
}

/// Whether a candidate's text fits (ignoring its icon), at which variant, and if it doesn't because a single box or
/// a circle hit another symbol's shape: that symbol's candidate number and which shape.
#[derive(Clone, Copy)]
struct TextFit {
    fits: bool,
    variant: Option<usize>,
    blocked_by: Option<(u32, u32)>,
}

/// How the candidate's text fits; `None` if it has no text. `finite`: every coordinate is known to be finite.
fn fit_text(
    grid: &CollisionGrid,
    area: &CollisionBox,
    c: &Candidate<'_>,
    previous: Option<usize>,
    finite: bool,
) -> Option<TextFit> {
    Some(match c.text? {
        Shape::Boxes(boxes) => {
            let (variant, first_hit) = choose_variant(grid, area, boxes, previous, c.allow_overlap);
            let blocked_by = first_hit.filter(|_| boxes.len() == 1).map(|by| (by, HIT_TEXT));
            TextFit { fits: variant.is_some(), variant, blocked_by }
        }
        Shape::Circles(circles) => {
            let in_range = (finite || circles.iter().all(CollisionCircle::is_finite))
                && circles.iter().any(|circle| touches(&circle.bounds(), area));
            let hit = if in_range && !c.allow_overlap {
                circles.iter().zip(0..).find_map(|(circle, k)| Some((grid.finite_circle_hit(circle)?, k)))
            } else {
                None
            };
            TextFit { fits: in_range && hit.is_none(), variant: None, blocked_by: hit }
        }
    })
}

/// Inserts placed text: the variant's box, or every circle.
fn insert_text(grid: &mut CollisionGrid, text: Shape<'_>, variant: Option<usize>, owner: u32) {
    match text {
        Shape::Boxes(boxes) => {
            if let Some(b) = variant.and_then(|v| boxes.get(v)) {
                grid.insert_owned_box(b, owner);
            }
        }
        Shape::Circles(circles) => circles.iter().for_each(|circle| grid.insert_owned_circle(circle, owner)),
    }
}

/// The text variant to place: the previous one if it fits, else the first that does. With `allow_overlap`, the first
/// in range (trying the previous one first) when none fits. `None` if nothing can be placed. Also: the owner of what
/// the first variant tried hit, if it was in range and hit something.
fn choose_variant(
    grid: &CollisionGrid,
    area: &CollisionBox,
    boxes: &[CollisionBox],
    previous: Option<usize>,
    allow_overlap: bool,
) -> (Option<usize>, Option<u32>) {
    let previous = previous.filter(|&v| v < boxes.len());
    let order = previous.into_iter().chain((0..boxes.len()).filter(|&v| Some(v) != previous));
    let (mut overlapping, mut first_hit) = (None, None);
    for (tried, v) in order.enumerate() {
        let b = &boxes[v];
        if !in_range(b, area) {
            continue;
        }
        match grid.finite_box_hit(b) {
            None => return (Some(v), first_hit),
            Some(by) if tried == 0 => first_hit = Some(by),
            Some(_) => {}
        }
        if allow_overlap && overlapping.is_none() {
            overlapping = Some(v);
        }
    }
    (overlapping, first_hit)
}

/// Whether the shape of `c` that `hit` names (see [`Blocker`]) hits a shape that `other`, decided earlier in this
/// pass as `placed`, put in the grid, so that `c` is hidden again without a query. Only shapes whose hit hides the whole
/// symbol count: the icon, or the text unless it's optional next to an icon.
fn hit_again(c: &Candidate<'_>, hit: u32, other: &Candidate<'_>, placed: &SymbolPlacement) -> bool {
    if other.ignore_placement || !(placed.text || placed.icon) {
        return false;
    }
    let text_hides = c.icon.is_none() || !c.optional;
    match (hit, c.text) {
        (HIT_ICON, _) => c.icon.is_some_and(|icon| box_hits_placed(&icon, other, placed)),
        (HIT_TEXT, Some(Shape::Boxes([b]))) => text_hides && box_hits_placed(b, other, placed),
        (k, Some(Shape::Circles(circles))) => {
            text_hides && circles.get(k as usize).is_some_and(|circle| circle_hits_placed(circle, other, placed))
        }
        _ => false,
    }
}

/// Whether a grid query for the box would hit a shape `other` placed (and put in the grid).
fn box_hits_placed(b: &CollisionBox, other: &Candidate<'_>, placed: &SymbolPlacement) -> bool {
    (placed.icon && other.icon.is_some_and(|icon| grid::box_finds_box(b, &icon)))
        || (placed.text
            && match other.text {
                Some(Shape::Boxes(boxes)) => {
                    placed.variant.and_then(|v| boxes.get(v)).is_some_and(|t| grid::box_finds_box(b, t))
                }
                Some(Shape::Circles(circles)) => circles.iter().any(|circle| grid::box_finds_circle(b, circle)),
                None => false,
            })
}

/// Whether a grid query for the circle would hit a shape `other` placed (and put in the grid).
fn circle_hits_placed(c: &CollisionCircle, other: &Candidate<'_>, placed: &SymbolPlacement) -> bool {
    (placed.icon && other.icon.is_some_and(|icon| grid::circle_finds_box(c, &icon)))
        || (placed.text
            && match other.text {
                Some(Shape::Boxes(boxes)) => {
                    placed.variant.and_then(|v| boxes.get(v)).is_some_and(|t| grid::circle_finds_box(c, t))
                }
                Some(Shape::Circles(circles)) => circles.iter().any(|circle| grid::circle_finds_circle(c, circle)),
                None => false,
            })
}

/// Rule 3 of the module docs for candidate `index` (`c`), which has a part shown but no longer placed, once every
/// placed part's window is set and the parts held before it are in the grid: keeps the part shown while it overlaps
/// no shown shape, until the first placed part it overlaps is shown (if any), and puts it in the grid for the parts
/// held after it; hides it otherwise.
fn hold(grid: &mut CollisionGrid, states: &mut States, hints: &[u32], c: &Candidate<'_>, index: usize, now_ns: u64) {
    let slot = hints[index] as usize;
    let state = states.slots[slot].1;
    let text_wants = !state.text_placed && state.text_shown.shows(now_ns);
    let icon_wants = !state.icon_placed && state.icon_shown.shows(now_ns);
    // Held text stays at its last variant.
    let text_box = match c.text {
        Some(Shape::Boxes(boxes)) => state.variant().and_then(|v| boxes.get(v)),
        _ => None,
    };
    let (mut text_until, mut icon_until) = {
        let window = |owner: u32| {
            let other = &states.slots[hints[(owner >> 1) as usize] as usize].1;
            if owner & 1 == 1 { other.icon_shown } else { other.text_shown }
        };
        let until = |boxes: &[CollisionBox], circles: &[CollisionCircle]| {
            if c.allow_overlap {
                Some(u64::MAX)
            } else {
                hold_until(grid, boxes, circles, index as u32, &window, now_ns)
            }
        };
        let icon_until = match c.icon {
            Some(icon) if icon_wants => until(std::slice::from_ref(&icon), &[]),
            _ => None,
        };
        let text_until = match c.text {
            _ if !text_wants => None,
            Some(Shape::Boxes(_)) => text_box.and_then(|b| until(std::slice::from_ref(b), &[])),
            Some(Shape::Circles(circles)) => until(&[], circles),
            None => None,
        };
        (text_until, icon_until)
    };
    if c.text.is_some() && c.icon.is_some() {
        // As in placement: a non-optional symbol's text and icon go together, and text never shows without its icon.
        if !c.optional && text_wants && icon_wants {
            let both = text_until.zip(icon_until).map(|(text, icon)| text.min(icon));
            (text_until, icon_until) = (both, both);
        }
        // Until when the icon is shown: held, or placed and shown.
        let icon_end = if icon_wants {
            icon_until
        } else {
            (state.icon_placed && state.icon_shown.shows(now_ns)).then_some(u64::MAX)
        };
        text_until = text_until.zip(icon_end).map(|(text, icon)| text.min(icon));
    }

    let state = &mut states.slots[slot].1;
    if text_wants {
        state.text_shown = text_until.map_or(Window::NEVER, |until| Window { until, ..state.text_shown });
    }
    if icon_wants {
        state.icon_shown = icon_until.map_or(Window::NEVER, |until| Window { until, ..state.icon_shown });
    }
    if c.ignore_placement {
        return;
    }
    if let (Some(_), Some(icon)) = (icon_until, &c.icon) {
        grid.insert_owned_box(icon, owner(index, true));
    }
    if text_until.is_some() {
        match c.text {
            Some(Shape::Boxes(_)) => text_box.into_iter().for_each(|b| grid.insert_owned_box(b, owner(index, false))),
            Some(Shape::Circles(circles)) => {
                circles.iter().for_each(|circle| grid.insert_owned_circle(circle, owner(index, false)))
            }
            None => {}
        }
    }
}

/// Until when a part of candidate `own` with these shapes may stay shown without its placement (see [`hold`]): `None`
/// if a shape overlaps a shape shown at `now_ns` (other than the candidate's own) or isn't finite; else the instant the
/// first placed part it overlaps will be shown, `u64::MAX` if none. `window` tells when the part a grid owner names is
/// shown.
fn hold_until(
    grid: &CollisionGrid,
    boxes: &[CollisionBox],
    circles: &[CollisionCircle],
    own: u32,
    window: &impl Fn(u32) -> Window,
    now_ns: u64,
) -> Option<u64> {
    let mut until = u64::MAX;
    let mut visit = |owner: u32| {
        if owner >> 1 == own {
            return true;
        }
        let w = window(owner);
        if w.shows(now_ns) {
            return false;
        }
        // Placed, and waiting out its delay.
        until = until.min(w.from);
        true
    };
    for b in boxes {
        if !b.is_finite() || !grid.visit_box_hits(b, &mut visit) {
            return None;
        }
    }
    for c in circles {
        if !c.is_finite() || !grid.visit_circle_hits(c, &mut visit) {
            return None;
        }
    }
    Some(until)
}
