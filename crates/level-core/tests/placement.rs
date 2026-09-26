//! Label placement: collision semantics, variable anchors, line labels, what is shown (delay, resume, hold,
//! commitment, off-screen jumps) and fades, forgetting, determinism, property tests checking every pass against a
//! brute-force model and shown labels for overlaps, and flicker tests that pan and zoom dense scenes pass by pass.

use std::collections::HashMap;

use level_core::placement::{
    Candidate, CollisionBox, CollisionCircle, DEFAULT_MARGIN, FADE_DURATION_NS, FORGET_AFTER_NS, MIN_SHOWN_NS,
    Placement, SHOW_DELAY_NS, Shape, SymbolOpacity, SymbolPlacement, SymbolShown,
};
use proptest::prelude::*;

const VIEW: [f32; 2] = [400.0, 300.0];
const MS: u64 = 1_000_000;

fn bx(x0: f32, y0: f32, x1: f32, y1: f32) -> CollisionBox {
    CollisionBox::new([x0, y0], [x1, y1])
}

fn circle(x: f32, y: f32, r: f32) -> CollisionCircle {
    CollisionCircle::new([x, y], r)
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-6
}

/// A symbol that owns its shapes (a [`Candidate`] borrows them).
#[derive(Clone, Debug)]
struct Sym {
    id: u32,
    text: Option<Text>,
    icon: Option<CollisionBox>,
    allow_overlap: bool,
    ignore_placement: bool,
    optional: bool,
    obstacle: bool,
}

#[derive(Clone, Debug)]
enum Text {
    Boxes(Vec<CollisionBox>),
    Circles(Vec<CollisionCircle>),
}

impl Sym {
    fn new(id: u32) -> Self {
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

    fn text(id: u32, b: CollisionBox) -> Self {
        Self { text: Some(Text::Boxes(vec![b])), ..Self::new(id) }
    }

    fn variants(id: u32, boxes: Vec<CollisionBox>) -> Self {
        Self { text: Some(Text::Boxes(boxes)), ..Self::new(id) }
    }

    fn line(id: u32, circles: Vec<CollisionCircle>) -> Self {
        Self { text: Some(Text::Circles(circles)), ..Self::new(id) }
    }

    fn icon(id: u32, b: CollisionBox) -> Self {
        Self { icon: Some(b), ..Self::new(id) }
    }

    fn with_icon(self, b: CollisionBox) -> Self {
        Self { icon: Some(b), ..self }
    }

    fn candidate(&self) -> Candidate<'_> {
        Candidate {
            id: self.id,
            text: self.text.as_ref().map(|t| match t {
                Text::Boxes(boxes) => Shape::Boxes(boxes),
                Text::Circles(circles) => Shape::Circles(circles),
            }),
            icon: self.icon,
            allow_overlap: self.allow_overlap,
            ignore_placement: self.ignore_placement,
            optional: self.optional,
            obstacle: self.obstacle,
        }
    }

    fn translated(&self, d: [f32; 2]) -> Sym {
        Sym {
            text: self.text.as_ref().map(|t| match t {
                Text::Boxes(boxes) => Text::Boxes(boxes.iter().map(|b| b.translated(d)).collect()),
                Text::Circles(circles) => Text::Circles(circles.iter().map(|c| c.translated(d)).collect()),
            }),
            icon: self.icon.map(|b| b.translated(d)),
            ..self.clone()
        }
    }

    /// The text's shapes at a variant.
    fn text_shapes(&self, variant: Option<usize>) -> Vec<Solid> {
        match self.text.as_ref() {
            Some(Text::Boxes(boxes)) => vec![Solid::Box(boxes[variant.expect("placed boxes have a variant")])],
            Some(Text::Circles(circles)) => circles.iter().map(|&c| Solid::Circle(c)).collect(),
            None => Vec::new(),
        }
    }

    /// The shapes shown for a placement result.
    fn shown(&self, r: &SymbolPlacement) -> Vec<Solid> {
        let mut out = if r.text { self.text_shapes(r.variant) } else { Vec::new() };
        if r.icon {
            out.push(Solid::Box(self.icon.unwrap()));
        }
        out
    }
}

fn place(placement: &mut Placement, syms: &[Sym], now_ns: u64) -> Vec<SymbolPlacement> {
    let candidates: Vec<Candidate<'_>> = syms.iter().map(Sym::candidate).collect();
    placement.place(&candidates, VIEW, now_ns);
    placement.results().to_vec()
}

#[derive(Clone, Copy, Debug)]
enum Solid {
    Box(CollisionBox),
    Circle(CollisionCircle),
}

impl Solid {
    fn hits(&self, other: &Solid) -> bool {
        match (self, other) {
            (Solid::Box(a), Solid::Box(b)) => a.intersects(b),
            (Solid::Box(a), Solid::Circle(c)) | (Solid::Circle(c), Solid::Box(a)) => a.intersects_circle(c),
            (Solid::Circle(a), Solid::Circle(b)) => a.intersects(b),
        }
    }
}

/// Whether a box touches the viewport plus the default margin.
fn in_range(b: &CollisionBox, view: [f32; 2]) -> bool {
    let m = DEFAULT_MARGIN;
    b.is_finite() && b.max[0] >= -m && b.min[0] <= view[0] + m && b.max[1] >= -m && b.min[1] <= view[1] + m
}

/// What the previous pass decided for a symbol, as the next pass sees it.
#[derive(Clone, Copy, Debug, Default)]
struct Prev {
    text: bool,
    icon: bool,
    variant: Option<usize>,
}

/// Updates what the next pass sees of the last one: each symbol's decision, and the variant its text was last placed
/// at (kept while it isn't placed, as placement keeps it, even when an instance with fewer variants came first). Ids
/// missing from the pass count as hidden.
fn remember(last: &mut HashMap<u32, Prev>, syms: &[&Sym], results: &[SymbolPlacement]) {
    for prev in last.values_mut() {
        (prev.text, prev.icon) = (false, false);
    }
    for (s, r) in syms.iter().zip(results).filter(|(_, r)| !r.duplicate) {
        let prev = last.entry(s.id).or_default();
        let variant = if r.text && r.variant.is_some() { r.variant } else { prev.variant };
        *prev = Prev { text: r.text, icon: r.icon, variant };
    }
}

/// Checks a pass's results against a brute-force model of the rules: obstacles, then candidates committed to, come
/// first, text and icon
/// go together (or the icon alone, for optional text), variants are tried previous first then in order, everything
/// placed is in range and overlaps nothing placed before it (unless allowed), a hidden optional text is retried after
/// every candidate, only the first of a repeated id counts, and nothing that fits is left out.
fn check_pass(syms: &[&Sym], results: &[SymbolPlacement], view: [f32; 2], prev: &dyn Fn(u32) -> Prev) {
    assert_eq!(syms.len(), results.len());
    // Placed, blocking shapes and the symbol they belong to.
    let mut blockers: Vec<(usize, Solid)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut deferred = Vec::new();
    let clear = |blockers: &[(usize, Solid)], own: usize, shape: &Solid| {
        !blockers.iter().any(|(owner, b)| *owner != own && b.hits(shape))
    };
    let fits = |blockers: &[(usize, Solid)], s: &Sym, own: usize, shape: &Solid| {
        s.allow_overlap || clear(blockers, own, shape)
    };
    // The variant the model places (and whether the text fits): the previous variant first, then in order, one that
    // hits nothing; failing that, with allow_overlap, the first in range.
    let text_fit = |blockers: &[(usize, Solid)], s: &Sym, own: usize| -> (bool, Option<usize>) {
        match s.text.as_ref() {
            Some(Text::Boxes(boxes)) => {
                let previous = prev(s.id).variant.filter(|&v| v < boxes.len());
                let order: Vec<usize> =
                    previous.into_iter().chain((0..boxes.len()).filter(|&v| Some(v) != previous)).collect();
                let fitting = order
                    .iter()
                    .copied()
                    .find(|&v| in_range(&boxes[v], view) && clear(blockers, own, &Solid::Box(boxes[v])));
                let forced = order.iter().copied().find(|&v| in_range(&boxes[v], view)).filter(|_| s.allow_overlap);
                let variant = fitting.or(forced);
                (variant.is_some(), variant)
            }
            Some(Text::Circles(circles)) => {
                let ok = circles.iter().any(|c| in_range(&c.bounds(), view))
                    && circles.iter().all(|c| c.is_finite() && fits(blockers, s, own, &Solid::Circle(*c)));
                (ok, None)
            }
            None => (false, None),
        }
    };
    // The order the pass takes them in: obstacles, then candidates committed to, each group in the caller's order.
    let (obstacles, others): (Vec<usize>, Vec<usize>) = (0..syms.len()).partition(|&i| syms[i].obstacle);
    let (committed, rest): (Vec<usize>, Vec<usize>) = others.into_iter().partition(|&i| results[i].committed);
    assert!(obstacles.iter().all(|&i| !results[i].committed), "obstacles aren't committed to");
    for i in obstacles.into_iter().chain(committed).chain(rest) {
        let (s, r) = (syms[i], &results[i]);
        if !seen.insert(s.id) {
            assert!(r.duplicate && !r.text && !r.icon, "{s:?}");
            continue;
        }
        assert!(!r.duplicate);
        let p = prev(s.id);
        let defer = s.optional && s.icon.is_some() && s.text.is_some() && p.icon && !p.text;
        let icon_fits = s.icon.map(|b| in_range(&b, view) && fits(&blockers, s, i, &Solid::Box(b)));
        let (text_fits, variant) =
            if defer || icon_fits == Some(false) { (false, None) } else { text_fit(&blockers, s, i) };
        let expected = match (s.text.is_some(), icon_fits) {
            (true, Some(icon)) if s.optional => (text_fits && icon, icon),
            (true, Some(icon)) => (text_fits && icon, text_fits && icon),
            (true, None) => (text_fits, false),
            (false, Some(icon)) => (false, icon),
            (false, None) => (false, false),
        };
        if defer {
            // Only the icon now; the text after every candidate.
            assert_eq!(r.icon, expected.1, "{s:?} (previously {p:?})");
            deferred.push(i);
            if r.icon && !s.ignore_placement {
                blockers.push((i, Solid::Box(s.icon.unwrap())));
            }
            continue;
        }
        assert_eq!((r.text, r.icon), expected, "{s:?} (previously {p:?})");
        check_variant(s, r, variant, p);
        if !s.ignore_placement {
            blockers.extend(s.shown(r).into_iter().map(|shape| (i, shape)));
        }
    }
    for i in deferred {
        let (s, r) = (syms[i], &results[i]);
        // Against everything placed, except its own icon.
        let (fits, variant) = if r.icon { text_fit(&blockers, s, i) } else { (false, None) };
        assert_eq!(r.text, fits, "deferred text of {s:?}");
        check_variant(s, r, variant, prev(s.id));
        if r.text && !s.ignore_placement {
            blockers.extend(s.text_shapes(r.variant).into_iter().map(|shape| (i, shape)));
        }
    }
    // And, as a direct statement of the main promise: shown shapes of different symbols never overlap unless one of
    // them allows it.
    let shown: Vec<(&Sym, Vec<Solid>)> = syms
        .iter()
        .zip(results)
        .filter(|(s, _)| !s.allow_overlap && !s.ignore_placement)
        .map(|(s, r)| (*s, s.shown(r)))
        .filter(|(_, shapes)| !shapes.is_empty())
        .collect();
    for (i, (a, shapes_a)) in shown.iter().enumerate() {
        for (b, shapes_b) in &shown[i + 1..] {
            let overlap = shapes_a.iter().any(|sa| shapes_b.iter().any(|sb| sa.hits(sb)));
            assert!(!overlap, "{a:?} and {b:?} overlap");
        }
    }
}

/// The variant reported: the one placed, or the remembered one while the text isn't placed.
fn check_variant(s: &Sym, r: &SymbolPlacement, placed: Option<usize>, p: Prev) {
    match &s.text {
        Some(Text::Boxes(boxes)) => {
            let expected = if r.text { placed } else { p.variant.filter(|&v| v < boxes.len()) };
            assert_eq!(r.variant, expected, "{s:?} (previously {p:?})");
        }
        _ => assert_eq!(r.variant, None),
    }
}

fn first_pass(_: u32) -> Prev {
    Prev::default()
}

#[test]
fn text_and_icon_show_together() {
    let mut p = Placement::new();
    let blocker = Sym::text(1, bx(0.0, 0.0, 50.0, 20.0));
    // The icon fits, the text doesn't: neither shows.
    let a = Sym::text(2, bx(40.0, 0.0, 90.0, 20.0)).with_icon(bx(100.0, 0.0, 120.0, 20.0));
    // The text fits, the icon doesn't: neither shows.
    let b = Sym::text(3, bx(200.0, 0.0, 250.0, 20.0)).with_icon(bx(10.0, 5.0, 30.0, 25.0));
    // Both fit.
    let c = Sym::text(4, bx(200.0, 100.0, 250.0, 120.0)).with_icon(bx(180.0, 100.0, 200.0, 120.0));
    let syms = [blocker, a, b, c];
    let r = place(&mut p, &syms, 0);
    let shown: Vec<(bool, bool)> = r.iter().map(|r| (r.text, r.icon)).collect();
    assert_eq!(shown, [(true, false), (false, false), (false, false), (true, true)]);
    // Nothing of the symbols that didn't show blocks anything.
    let probe = Sym::icon(5, bx(100.0, 0.0, 120.0, 20.0));
    let syms = [syms[0].clone(), syms[1].clone(), probe];
    assert!(place(&mut p, &syms, MS)[2].icon);
}

#[test]
fn optional_text_leaves_the_icon() {
    let mut p = Placement::new();
    let blocker = Sym::text(1, bx(0.0, 0.0, 50.0, 20.0));
    let mut a = Sym::text(2, bx(40.0, 0.0, 90.0, 20.0)).with_icon(bx(100.0, 0.0, 120.0, 20.0));
    a.optional = true;
    // Optional text whose icon doesn't fit: nothing shows (text never shows without its icon).
    let mut b = Sym::text(3, bx(200.0, 0.0, 250.0, 20.0)).with_icon(bx(10.0, 5.0, 30.0, 25.0));
    b.optional = true;
    let r = place(&mut p, &[blocker, a, b], 0);
    assert_eq!((r[1].text, r[1].icon), (false, true));
    assert_eq!((r[2].text, r[2].icon), (false, false));
}

#[test]
fn optional_text_never_displaces_a_label_on_screen() {
    // x's icon shows alone, its text blocked by y. Next pass, x comes first (a lower id, as plain id order would put
    // it): its hidden text is still only tried after y, so y keeps its place.
    let mut p = Placement::new();
    let y = Sym::text(5, bx(50.0, 0.0, 100.0, 20.0));
    let mut x = Sym::text(2, bx(20.0, 0.0, 70.0, 20.0)).with_icon(bx(0.0, 0.0, 20.0, 20.0));
    x.optional = true;
    let r = place(&mut p, &[y.clone(), x.clone()], 0);
    assert_eq!((r[0].text, r[1].text, r[1].icon), (true, false, true));
    assert_eq!((p.placed_since(5), p.placed_since(2)), (Some(1), Some(1)));
    let r = place(&mut p, &[x.clone(), y.clone()], 100 * MS);
    assert_eq!((r[0].text, r[0].icon, r[1].text), (false, true, true));
    // Once y is gone, the text comes back, next to its own icon (which it touches but doesn't overlap).
    let r = place(&mut p, std::slice::from_ref(&x), 200 * MS);
    assert_eq!((r[0].text, r[0].icon), (true, true));
    // Even when text and icon overlap each other, the retried text isn't blocked by its own icon.
    let mut z = Sym::text(7, bx(200.0, 0.0, 260.0, 20.0)).with_icon(bx(220.0, 0.0, 240.0, 20.0));
    z.optional = true;
    let w = Sym::text(8, bx(250.0, 0.0, 300.0, 20.0));
    place(&mut p, &[w, z.clone()], 300 * MS);
    let r = place(&mut p, std::slice::from_ref(&z), 400 * MS);
    assert_eq!((r[0].text, r[0].icon), (true, true));
}

#[test]
fn placed_since_counts_unbroken_passes() {
    let mut p = Placement::new();
    let a = Sym::text(1, bx(0.0, 0.0, 50.0, 20.0));
    let b = Sym::text(2, bx(40.0, 0.0, 90.0, 20.0));
    place(&mut p, std::slice::from_ref(&a), 0);
    place(&mut p, &[a.clone(), b.clone()], MS);
    assert_eq!((p.placed_since(1), p.placed_since(2), p.placed_since(3)), (Some(1), None, None));
    place(&mut p, &[b.clone(), a.clone()], 2 * MS);
    assert_eq!((p.placed_since(1), p.placed_since(2)), (None, Some(3)));
    place(&mut p, std::slice::from_ref(&b), 3 * MS);
    assert!(!p.is_placed(1) && p.is_placed(2) && p.placed_since(2) == Some(3));
}

#[test]
fn a_remembered_blocker_never_changes_a_decision() {
    // A hidden label first retests the symbol that hid it last pass. Here that symbol moves away, comes back, stops
    // blocking, comes after it, shrinks, and every pass is checked against the brute-force model, which knows nothing
    // of remembered blockers.
    let a = Sym::text(1, bx(0.0, 0.0, 50.0, 20.0)).with_icon(bx(50.0, 0.0, 70.0, 20.0));
    // b's text hits a's text and icon, c's icon hits a's icon (and b's text), the line's last circle hits a's text.
    let b = Sym::text(2, bx(40.0, 10.0, 90.0, 30.0));
    let c = Sym::icon(3, bx(60.0, 5.0, 80.0, 15.0));
    let line = Sym::line(4, vec![circle(10.0, 60.0, 8.0), circle(10.0, 40.0, 8.0), circle(10.0, 24.0, 8.0)]);
    let moved = a.translated([200.0, 150.0]);
    let passive = Sym { ignore_placement: true, ..a.clone() };
    let small = Sym { text: Some(Text::Boxes(vec![bx(0.0, 0.0, 30.0, 15.0)])), ..a.clone() };
    let pushy = Sym { allow_overlap: true, ..b.clone() };
    let with = |first: &Sym, b: &Sym| vec![first.clone(), b.clone(), c.clone(), line.clone()];
    let passes: Vec<(Vec<Sym>, [bool; 3])> = vec![
        (with(&a, &b), [false, false, false]),
        (with(&a, &b), [false, false, false]),
        (with(&moved, &b), [true, false, true]),
        (with(&a, &b), [false, false, false]),
        (with(&passive, &b), [true, false, true]),
        (with(&a, &b), [false, false, false]),
        (vec![b.clone(), c.clone(), line.clone(), a.clone()], [true, false, true]),
        (with(&a, &b), [false, false, false]),
        (with(&small, &b), [false, false, true]),
        (with(&small, &pushy), [true, false, true]),
        (with(&a, &b), [false, false, false]),
    ];
    let mut p = Placement::new();
    let mut last: HashMap<u32, Prev> = HashMap::new();
    for (k, (syms, expected)) in passes.iter().enumerate() {
        // A second apart, so no candidate is committed to and the caller's order holds.
        let r = place(&mut p, syms, k as u64 * 1000 * MS);
        check_pass(&syms.iter().collect::<Vec<_>>(), &r, VIEW, &|id| last.get(&id).copied().unwrap_or_default());
        remember(&mut last, &syms.iter().collect::<Vec<_>>(), &r);
        let shown = |id: u32| syms.iter().zip(&r).any(|(s, r)| s.id == id && (r.text || r.icon));
        assert_eq!([shown(2), shown(3), shown(4)], *expected, "pass {k}");
    }
}

#[test]
fn allow_overlap_places_through_collisions_and_still_blocks() {
    let mut p = Placement::new();
    let a = Sym::text(1, bx(0.0, 0.0, 50.0, 20.0));
    let mut b = Sym::text(2, bx(40.0, 0.0, 90.0, 20.0));
    b.allow_overlap = true;
    let c = Sym::text(3, bx(80.0, 0.0, 130.0, 20.0)); // overlaps only b
    let r = place(&mut p, &[a, b, c], 0);
    assert_eq!(r.iter().map(|r| r.text).collect::<Vec<_>>(), [true, true, false]);
}

#[test]
fn ignore_placement_blocks_nothing() {
    let mut p = Placement::new();
    let a = Sym::text(1, bx(0.0, 0.0, 50.0, 20.0));
    let mut b = Sym::text(2, bx(40.0, 0.0, 90.0, 20.0)); // must still fit itself
    b.ignore_placement = true;
    let mut c = Sym::text(3, bx(100.0, 0.0, 150.0, 20.0));
    c.ignore_placement = true;
    let d = Sym::text(4, bx(120.0, 0.0, 170.0, 20.0)); // overlaps only c
    let r = place(&mut p, &[a, b, c, d], 0);
    assert_eq!(r.iter().map(|r| r.text).collect::<Vec<_>>(), [true, false, true, true]);
}

#[test]
fn symbols_are_placed_in_the_margin_but_not_beyond() {
    let mut p = Placement::new();
    let syms = [
        Sym::text(1, bx(-60.0, 10.0, -20.0, 30.0)),   // in the margin, off screen
        Sym::text(2, bx(-160.0, 10.0, -110.0, 30.0)), // beyond the margin
        Sym::text(3, bx(-120.0, 50.0, -90.0, 70.0)),  // straddles the margin's edge
        Sym::text(4, bx(-10.0, 55.0, 30.0, 75.0)),    // straddles the screen's edge
        Sym::text(5, bx(-100.0, 60.0, -95.0, 70.0)),  // in the margin, blocked by 3
        Sym::text(6, bx(390.0, 290.0, 420.0, 320.0)), // on screen by a corner
    ];
    let r = place(&mut p, &syms, 0);
    assert_eq!(r.iter().map(|r| r.text).collect::<Vec<_>>(), [true, false, true, true, false, true]);
    assert_eq!(r.iter().map(|r| r.offscreen).collect::<Vec<_>>(), [true, true, true, false, true, false]);
    // A symbol crossing the screen's edge collides with one in the margin.
    let syms = [Sym::text(1, bx(-60.0, 10.0, -20.0, 30.0)), Sym::text(7, bx(-30.0, 20.0, 20.0, 40.0))];
    assert!(!place(&mut p, &syms, MS)[1].text);
    // Not finite: never placed.
    let syms = [Sym::text(8, bx(f32::NAN, 0.0, 10.0, 10.0)), Sym::icon(9, bx(0.0, 0.0, f32::INFINITY, 10.0))];
    assert!(place(&mut p, &syms, 2 * MS).iter().all(|r| !r.text && !r.icon));
    // A wider margin places further out.
    p.set_margin(200.0);
    assert_eq!(p.margin(), 200.0);
    assert!(place(&mut p, &[Sym::text(2, bx(-160.0, 10.0, -110.0, 30.0))], 3 * MS)[0].text);
}

#[test]
fn variable_anchors_take_the_first_that_fits() {
    let mut p = Placement::new();
    let right = bx(110.0, 90.0, 190.0, 110.0);
    let left = bx(10.0, 90.0, 90.0, 110.0);
    let top = bx(60.0, 60.0, 140.0, 80.0);
    let blocker = Sym::text(1, bx(150.0, 95.0, 170.0, 105.0));
    let label = Sym::variants(2, vec![right, left, top]);
    let r = place(&mut p, &[blocker, label.clone()], 0);
    assert_eq!((r[1].text, r[1].variant), (true, Some(1)));
    assert_eq!(p.variant(2), Some(1));
    // Every variant blocked: not placed, and it remembers where it was (to fade out there).
    let wide = Sym::text(1, bx(0.0, 50.0, 200.0, 120.0));
    let r = place(&mut p, &[wide.clone(), label.clone()], 100 * MS);
    assert_eq!((r[1].text, r[1].variant), (false, Some(1)));
    // With allow_overlap it's placed anyway, at the first variant tried (the previous one).
    let mut forced = label.clone();
    forced.allow_overlap = true;
    let r = place(&mut p, &[wide, forced], 200 * MS);
    assert_eq!((r[1].text, r[1].variant), (true, Some(1)));
    let mut fresh = Placement::new();
    let mut forced = Sym::variants(3, vec![right, left, top]);
    forced.allow_overlap = true;
    let r = place(&mut fresh, &[Sym::text(1, bx(0.0, 50.0, 200.0, 120.0)), forced], 0);
    assert_eq!((r[1].text, r[1].variant), (true, Some(0)));
    // Variants beyond the margin are skipped.
    let mut edge = Placement::new();
    let r = place(&mut edge, &[Sym::variants(4, vec![bx(-300.0, 0.0, -200.0, 20.0), right])], 0);
    assert_eq!(r[0].variant, Some(1));
}

#[test]
fn variable_anchors_keep_the_previous_variant_while_it_fits() {
    let mut p = Placement::new();
    let (right, left, top) = (bx(110.0, 90.0, 190.0, 110.0), bx(10.0, 90.0, 90.0, 110.0), bx(60.0, 60.0, 140.0, 80.0));
    let label = Sym::variants(2, vec![right, left, top]);
    let on_right = Sym::text(1, bx(150.0, 95.0, 170.0, 105.0));
    let on_left = Sym::text(1, bx(30.0, 95.0, 50.0, 105.0));
    let on_sides = Sym::text(1, bx(30.0, 95.0, 170.0, 105.0));
    let on_all = Sym::text(1, bx(30.0, 70.0, 170.0, 105.0));
    // Passes a second apart: long after any label became shown, so none is committed to.
    let mut t = 0;
    let mut variant = |blocker: &Sym| {
        t += 1000 * MS;
        let r = place(&mut p, &[blocker.clone(), label.clone()], t)[1];
        (r.text, r.variant)
    };
    assert_eq!(variant(&on_right), (true, Some(1)));
    // The right is free again, but the left still fits: it stays.
    assert_eq!(variant(&Sym::new(1)), (true, Some(1)));
    // The left is taken: the first that fits in order, the right.
    assert_eq!(variant(&on_left), (true, Some(0)));
    // Nothing fits: hidden, remembering the right, and back there first when it can be.
    assert_eq!(variant(&on_all), (false, Some(0)));
    assert_eq!(variant(&Sym::new(1)), (true, Some(0)));
    assert_eq!(variant(&on_sides), (true, Some(2)));
    // A remembered variant the candidate no longer has is ignored.
    let r = place(&mut p, &[Sym::variants(2, vec![top])], t + 1000 * MS);
    assert_eq!(r[0].variant, Some(0));
}

#[test]
fn line_labels_need_every_circle() {
    let mut p = Placement::new();
    let road: Vec<CollisionCircle> = (0..8).map(|i| circle(100.0 + 16.0 * i as f32, 150.0, 8.0)).collect();
    // Overlaps the last circle only.
    let r = place(&mut p, &[Sym::icon(1, bx(205.0, 140.0, 215.0, 160.0)), Sym::line(2, road.clone())], 0);
    assert!(!r[1].text && r[1].variant.is_none());
    let r = place(&mut p, &[Sym::icon(1, bx(300.0, 140.0, 310.0, 160.0)), Sym::line(2, road.clone())], MS);
    assert!(r[1].text);
    // Its circles block others exactly: on the road, blocked; in the notch between two circles, not.
    let on_road = Sym::icon(3, bx(160.0, 145.0, 168.0, 155.0));
    let in_notch = Sym::icon(4, bx(155.0, 157.0, 157.0, 159.0));
    let r = place(&mut p, &[Sym::line(2, road.clone()), on_road, in_notch], 2 * MS);
    assert_eq!((r[0].text, r[1].icon, r[2].icon), (true, false, true));
    // Partly beyond the margin: placed while any circle is in range.
    let edge: Vec<CollisionCircle> = (0..8).map(|i| circle(-150.0 + 16.0 * i as f32, 150.0, 8.0)).collect();
    assert!(place(&mut p, &[Sym::line(5, edge)], 3 * MS)[0].text);
    let beyond: Vec<CollisionCircle> = (0..8).map(|i| circle(-300.0 + 16.0 * i as f32, 150.0, 8.0)).collect();
    assert!(!place(&mut p, &[Sym::line(6, beyond)], 4 * MS)[0].text);
    assert!(!place(&mut p, &[Sym::line(7, Vec::new())], 5 * MS)[0].text);
    let mut broken = road;
    broken[3].center[0] = f32::NAN;
    assert!(!place(&mut p, &[Sym::line(8, broken)], 6 * MS)[0].text);
}

#[test]
fn duplicates_are_placed_once() {
    let mut p = Placement::new();
    // The same label from a child tile (first: preferred) and from its fallback parent, drawn elsewhere.
    let child = Sym::text(7, bx(0.0, 0.0, 50.0, 20.0));
    let parent = Sym::text(7, bx(200.0, 0.0, 250.0, 20.0));
    let other = Sym::text(8, bx(210.0, 5.0, 260.0, 25.0)); // overlaps only the parent's copy
    let r = place(&mut p, &[child, parent, other], 0);
    assert!(r[0].text && !r[0].duplicate);
    assert!(r[1].duplicate && !r[1].text && !r[1].icon);
    assert!(r[2].text, "a duplicate blocks nothing");
    let r = place(&mut p, &[Sym::text(9, bx(0.0, 0.0, 50.0, 20.0)), Sym::text(7, bx(300.0, 0.0, 350.0, 20.0))], MS);
    assert!(r.iter().all(|r| r.text && !r.duplicate), "a new pass starts afresh");
}

#[test]
fn labels_are_shown_after_the_delay_then_fade_in_linearly() {
    assert_eq!((FADE_DURATION_NS, SHOW_DELAY_NS, MIN_SHOWN_NS), (200 * MS, 150 * MS, 500 * MS));
    let mut p = Placement::new();
    let t0 = 1_000 * MS;
    place(&mut p, &[Sym::text(1, bx(10.0, 10.0, 60.0, 30.0)).with_icon(bx(0.0, 10.0, 10.0, 30.0))], t0);
    // Placed at once; shown 150 ms later, with no pass in between; fully in 200 ms after that.
    assert!(p.is_placed(1) && p.placed_since(1) == Some(1));
    let table = [(0, 0.0), (100, 0.0), (150, 0.0), (170, 0.1), (200, 0.25), (250, 0.5), (300, 0.75), (350, 1.0)];
    for (ms, expected) in table.into_iter().chain([(900, 1.0)]) {
        let o = p.opacity(1, t0 + ms * MS);
        assert!(close(o.text, expected) && o.text == o.icon, "{ms} ms: {o:?}");
    }
    assert_eq!(p.shown(1, t0 + 149 * MS), SymbolShown { text: false, icon: false });
    assert_eq!(p.shown(1, t0 + 150 * MS), SymbolShown { text: true, icon: true });
    assert_eq!(p.opacity(1, t0 + 350 * MS), SymbolOpacity { text: 1.0, icon: 1.0 });
    // Frames are needed through the delay and the fade.
    assert!(p.is_fading(t0) && p.is_fading(t0 + 349 * MS) && !p.is_fading(t0 + 351 * MS));
    assert!(p.opacity(2, t0).is_hidden() && p.shown(2, t0) == SymbolShown::default(), "unknown ids are hidden");
}

#[test]
fn placements_shorter_than_the_delay_are_never_seen() {
    let mut p = Placement::new();
    let low = Sym::text(2, bx(10.0, 10.0, 60.0, 30.0));
    let high = Sym::text(1, bx(40.0, 10.0, 90.0, 30.0));
    // A pass every 16 ms: low is placed at 0 ms, until high (a higher layer, first in order) arrives at 144 ms and
    // takes its place.
    let mut seen = 0.0f32;
    for k in 0..40u64 {
        let now = k * 16 * MS;
        let syms = if k < 9 { vec![low.clone()] } else { vec![high.clone(), low.clone()] };
        place(&mut p, &syms, now);
        for ms in 0..16 {
            seen = seen.max(p.opacity(2, now + ms * MS).text);
        }
        assert_eq!(p.is_placed(2), k < 9);
    }
    assert_eq!(seen, 0.0, "low was never visible");
    assert!(p.shown(1, 624 * MS).text && p.opacity(1, 624 * MS).text == 1.0, "high: shown from 294 ms, fully at 494");
}

#[test]
fn a_label_hidden_while_fading_out_resumes_at_once() {
    let mut p = Placement::new();
    let label = Sym::text(2, bx(10.0, 10.0, 60.0, 30.0));
    place(&mut p, std::slice::from_ref(&label), 0);
    assert_eq!(p.opacity(2, 250 * MS).text, 0.5);
    // Its tile goes away halfway in: it fades back out from 0.5, at the same rate.
    place(&mut p, &[], 250 * MS);
    assert!(!p.shown(2, 250 * MS).text);
    assert_eq!(p.opacity(2, 300 * MS).text, 0.25);
    assert_eq!(p.opacity(2, 350 * MS).text, 0.0);
    // Back at 300 ms, still at 0.25: shown again at once (no delay), and in at the same rate.
    place(&mut p, std::slice::from_ref(&label), 300 * MS);
    assert!(p.shown(2, 300 * MS).text);
    assert!(close(p.opacity(2, 350 * MS).text, 0.5));
    assert_eq!(p.opacity(2, 450 * MS).text, 1.0);
    assert!(p.is_fading(449 * MS) && !p.is_fading(451 * MS));
    // Gone long enough to fade out completely: coming back, it waits out the delay again.
    place(&mut p, &[], 1_000 * MS);
    place(&mut p, std::slice::from_ref(&label), 1_300 * MS);
    assert!(!p.shown(2, 1_300 * MS).text && p.shown(2, 1_450 * MS).text);
    assert_eq!(p.opacity(2, 1_450 * MS).text, 0.0);
}

#[test]
fn a_displaced_label_stays_until_its_displacer_is_shown_then_they_cross_fade() {
    let old = Sym::text(2, bx(10.0, 10.0, 60.0, 30.0));
    let new = Sym::text(1, bx(40.0, 10.0, 90.0, 30.0)); // a higher layer: first in order
    let t = 1_000 * MS; // long after old became shown (150 ms), so it isn't committed to any more
    for frames in [false, true] {
        let mut p = Placement::new();
        place(&mut p, std::slice::from_ref(&old), 0);
        // One pass at t, or one every 16 ms from t: the result is the same.
        let passes: Vec<u64> = if frames { (0..40).map(|k| t + k * 16 * MS).collect() } else { vec![t] };
        let check = |p: &Placement, now: u64| {
            let after = now.saturating_sub(t + SHOW_DELAY_NS) as f32 / FADE_DURATION_NS as f32;
            let (o_old, o_new) = (p.opacity(2, now).text, p.opacity(1, now).text);
            assert!(close(o_old, (1.0 - after).max(0.0)) && close(o_new, after.min(1.0)), "{now}: {o_old} {o_new}");
            // They cross-fade: never both more than partly visible.
            assert!(o_old + o_new <= 1.0 + 1e-6);
        };
        for (k, &now) in passes.iter().enumerate() {
            let r = place(&mut p, &[new.clone(), old.clone()], now);
            assert!(r[0].text && !r[1].text, "the newcomer is placed at once");
            let shown = (p.shown(2, now).text, p.shown(1, now).text);
            assert_eq!(shown, if now < t + SHOW_DELAY_NS { (true, false) } else { (false, true) });
            let next = passes.get(k + 1).copied().unwrap_or(t + 800 * MS);
            (now..next).step_by(4 * MS as usize).for_each(|at| check(&p, at));
        }
        if !frames {
            // With no pass after t, frames are still needed until the cross-fade ends.
            assert!(p.is_fading(t + 349 * MS) && !p.is_fading(t + 351 * MS));
        }
    }
}

#[test]
fn a_newcomer_displaced_during_its_delay_never_makes_the_shown_label_dip() {
    let mut p = Placement::new();
    let old = Sym::text(3, bx(10.0, 10.0, 60.0, 30.0));
    let new = Sym::text(2, bx(40.0, 10.0, 90.0, 30.0));
    let top = Sym::text(1, bx(85.0, 10.0, 130.0, 30.0)); // overlaps new, not old
    place(&mut p, std::slice::from_ref(&old), 0);
    let t = 1_000 * MS;
    for k in 0..40 {
        let now = t + k * 16 * MS;
        // new displaces old at t; from t + 48 ms, top displaces new, and old is placed again.
        let syms = if k < 3 { vec![new.clone(), old.clone()] } else { vec![top.clone(), new.clone(), old.clone()] };
        place(&mut p, &syms, now);
        assert_eq!(p.is_placed(3), k >= 3);
        for ms in 0..16 {
            assert_eq!(p.opacity(3, now + ms * MS).text, 1.0, "old never dips");
            assert_eq!(p.opacity(2, now + ms * MS).text, 0.0, "new is never seen");
        }
    }
    assert_eq!(p.opacity(1, t + 700 * MS).text, 1.0, "top: shown 150 ms after it was placed");
}

#[test]
fn a_label_shown_lately_is_not_displaced_until_it_has_been_shown_500_ms() {
    let mut p = Placement::new();
    let low = Sym::text(2, bx(10.0, 10.0, 60.0, 30.0));
    let high = Sym::text(1, bx(40.0, 10.0, 90.0, 30.0));
    place(&mut p, std::slice::from_ref(&low), 0);
    // low is shown from 150 ms. high, a higher layer, arrives at 200 ms, but low is placed first until 650 ms.
    for now in (200..1_200).step_by(50).map(|ms| ms * MS) {
        let r = place(&mut p, &[high.clone(), low.clone()], now);
        let committed = now < 150 * MS + MIN_SHOWN_NS;
        assert_eq!((r[1].committed, r[1].text, r[0].text), (committed, committed, !committed), "{now}");
        // high is placed at 650 ms and shown at 800 ms; low stays shown until then (fully from 350 ms), and high is
        // committed to for 500 ms from then.
        assert_eq!(p.shown(2, now).text, now < 800 * MS, "{now}");
        assert_eq!(p.opacity(2, now).text == 1.0, (350 * MS..=800 * MS).contains(&now), "{now}");
        assert_eq!(r[0].committed, (800 * MS..1_300 * MS).contains(&now), "{now}");
    }
    assert_eq!((p.opacity(2, 1_000 * MS).text, p.opacity(1, 1_000 * MS).text), (0.0, 1.0));
}

#[test]
fn obstacles_come_before_labels_committed_to() {
    let mut p = Placement::new();
    let label = Sym::text(2, bx(10.0, 10.0, 60.0, 30.0));
    place(&mut p, std::slice::from_ref(&label), 0);
    // The label is shown from 150 ms, so it is committed to until 650 ms. A marker comes down on it at 200 ms, given
    // after it even: obstacles go first all the same.
    let marker = Sym { obstacle: true, allow_overlap: true, ..Sym::icon(1, bx(40.0, 5.0, 70.0, 35.0)) };
    let r = place(&mut p, &[label.clone(), marker.clone()], 200 * MS);
    assert!(r[1].icon, "the marker is placed");
    assert!(!r[0].text, "the label makes way at once, though committed to");
    // Obstacles keep the caller's order among themselves: the first placed blocks what comes after, as usual.
    let late = Sym { obstacle: true, ..Sym::icon(3, bx(45.0, 5.0, 75.0, 35.0)) };
    let r = place(&mut p, &[label, marker, late], 300 * MS);
    assert!(r[1].icon && !r[2].icon && !r[0].text, "{r:?}");
}

#[test]
fn off_screen_decisions_jump() {
    let mut p = Placement::new();
    // New and placed off screen (in the margin): shown at once. New and placed on screen: waits, then fades in.
    let off = Sym::text(1, bx(-80.0, 10.0, -20.0, 30.0));
    let on = Sym::text(2, bx(200.0, 10.0, 250.0, 30.0));
    let r = place(&mut p, &[off.clone(), on.clone()], 0);
    assert!(r[0].offscreen && !r[1].offscreen);
    assert_eq!(p.opacity(1, 0), SymbolOpacity { text: 1.0, icon: 0.0 });
    assert_eq!(p.opacity(2, 0).text, 0.0);
    // Panned on screen, still placed: stays fully shown, and isn't committed to (nobody saw it appear).
    let r = place(&mut p, &[off.translated([100.0, 0.0]), on.clone()], 100 * MS);
    assert_eq!(p.opacity(1, 100 * MS).text, 1.0);
    assert!(!r[0].committed);
    // Hidden while off screen: gone at once, instead of fading out off screen and then on.
    let r = place(&mut p, &[Sym::text(3, bx(-90.0, 0.0, -10.0, 40.0)), off.clone()], 200 * MS);
    assert!(!r[1].text && r[1].offscreen);
    assert_eq!(p.opacity(1, 200 * MS).text, 0.0);
    // Text and icon both count: an icon on screen means the symbol isn't off screen.
    let straddling = Sym::text(4, bx(-80.0, 100.0, -20.0, 120.0)).with_icon(bx(-10.0, 100.0, 10.0, 120.0));
    let r = place(&mut p, &[straddling], 300 * MS);
    assert!(r[0].text && !r[0].offscreen);
    assert_eq!(p.opacity(4, 300 * MS).text, 0.0);
}

#[test]
fn unseen_ids_fade_out_and_are_forgotten() {
    let mut p = Placement::new();
    let a = Sym::text(1, bx(10.0, 10.0, 60.0, 30.0));
    let b = Sym::text(2, bx(100.0, 10.0, 160.0, 30.0));
    let hidden = Sym::text(3, bx(20.0, 15.0, 70.0, 35.0)); // always blocked by a
    place(&mut p, &[a.clone(), b.clone(), hidden.clone()], 0);
    let last_seen = 400 * MS;
    place(&mut p, &[a.clone(), b.clone(), hidden.clone()], last_seen);
    assert_eq!(p.opacity(2, last_seen).text, 1.0);
    // b's tile goes away: it fades out, is remembered for a while, then forgotten.
    let t = 500 * MS;
    place(&mut p, &[a.clone(), hidden.clone()], t);
    assert!(!p.is_placed(2) && p.variant(2) == Some(0));
    assert_eq!(p.opacity(2, t + 50 * MS).text, 0.75);
    assert_eq!(p.opacity(2, t + 200 * MS).text, 0.0);
    assert!(p.is_fading(t + 150 * MS));
    assert_eq!(p.len(), 3);
    place(&mut p, &[a.clone(), hidden.clone()], last_seen + FORGET_AFTER_NS - MS);
    assert_eq!(p.len(), 3, "not yet");
    place(&mut p, &[a.clone(), hidden.clone()], last_seen + FORGET_AFTER_NS);
    assert_eq!(p.len(), 2, "b is forgotten; the hidden one is seen every pass and stays");
    assert_eq!(p.variant(2), None);
    // Coming back, b is new: it fades in.
    let t = last_seen + FORGET_AFTER_NS + MS;
    place(&mut p, &[a, b, hidden], t);
    assert_eq!(p.opacity(2, t).text, 0.0);
    assert!(!p.is_empty());
    p.clear();
    assert!(p.is_empty() && p.results().is_empty() && !p.is_fading(0));
}

/// A deterministic generator for scenes.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // SplitMix64.
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * ((self.next() >> 40) as f32 / (1u64 << 24) as f32)
    }

    fn chance(&mut self, p: f32) -> bool {
        self.range(0.0, 1.0) < p
    }
}

/// Rounds to 1/8 px, so sums of coordinates and pan offsets (also in 1/8 px) are exact in f32.
fn q(v: f32) -> f32 {
    (v * 8.0).round() / 8.0
}

/// A dense scene in `[x0, x1] × [y0, y1]`: point labels (some with icons, half of those with optional text, some
/// with four variable anchors around their icon) and, with `lines`, line labels. With `centered`, every shape is
/// centred on its anchor and there are no variable anchors.
fn scene(seed: u64, n: u32, [x0, y0, x1, y1]: [f32; 4], lines: bool, centered: bool) -> Vec<Sym> {
    let mut rng = Rng(seed);
    (0..n)
        .map(|i| {
            // Ids in a different order from positions.
            let id = (1 + i) * 7919 % 100_003;
            let (x, y) = (q(rng.range(x0, x1)), q(rng.range(y0, y1)));
            let (w, h) = (q(rng.range(24.0, 110.0)), q(rng.range(12.0, 20.0)));
            if lines && rng.chance(0.2) {
                let count = 5 + (rng.next() % 11) as usize;
                let angle = rng.range(0.0, std::f32::consts::PI);
                let (dx, dy) = (angle.cos() * 12.0, angle.sin() * 12.0);
                let start = -(count as f32 - 1.0) / 2.0;
                let circles = (0..count)
                    .map(|k| circle(q(x + (start + k as f32) * dx), q(y + (start + k as f32) * dy), 7.0))
                    .collect();
                return Sym::line(id, circles);
            }
            let mut s = if !centered && rng.chance(0.3) {
                // Right of, left of, below and above an 18-px icon.
                Sym::variants(
                    id,
                    vec![
                        bx(x + 11.0, y - h / 2.0, x + 11.0 + w, y + h / 2.0),
                        bx(x - 11.0 - w, y - h / 2.0, x - 11.0, y + h / 2.0),
                        bx(x - w / 2.0, y + 11.0, x + w / 2.0, y + 11.0 + h),
                        bx(x - w / 2.0, y - 11.0 - h, x + w / 2.0, y - 11.0),
                    ],
                )
            } else {
                Sym::text(id, bx(x - w / 2.0, y - h / 2.0, x + w / 2.0, y + h / 2.0))
            };
            if rng.chance(0.4) {
                s.icon = Some(bx(x - 9.0, y - 9.0, x + 9.0, y + 9.0));
                s.optional = rng.chance(0.5);
            }
            s
        })
        .collect()
}

/// Checks what is shown at `now_ns`, after the last pass (over `syms`, with `results`) and before the next: text is
/// never shown without its icon, and the shown shapes of two symbols never overlap unless one of them allows it or
/// ignores placement. Returns how many parts are shown without being placed (held).
fn check_shown(p: &Placement, syms: &[&Sym], results: &[SymbolPlacement], now_ns: u64) -> usize {
    let mut drawn: Vec<(&Sym, Vec<Solid>)> = Vec::new();
    let mut held = 0;
    for (s, r) in syms.iter().zip(results).filter(|(_, r)| !r.duplicate) {
        let on = p.shown(s.id, now_ns);
        assert!((s.text.is_some() || !on.text) && (s.icon.is_some() || !on.icon), "{s:?}");
        assert!(!on.text || s.icon.is_none() || on.icon, "text shown without its icon at {now_ns}: {s:?}");
        held += usize::from(on.text && !r.text) + usize::from(on.icon && !r.icon);
        let mut shapes = if on.text { s.text_shapes(p.variant(s.id)) } else { Vec::new() };
        if on.icon {
            shapes.push(Solid::Box(s.icon.unwrap()));
        }
        if !s.allow_overlap && !s.ignore_placement && !shapes.is_empty() {
            drawn.push((*s, shapes));
        }
    }
    for (i, (a, shapes_a)) in drawn.iter().enumerate() {
        for (b, shapes_b) in &drawn[i + 1..] {
            let overlap = shapes_a.iter().any(|sa| shapes_b.iter().any(|sb| sa.hits(sb)));
            assert!(!overlap, "shown at {now_ns}, overlapping: {a:?} and {b:?}");
        }
    }
    held
}

/// Per symbol, what each pass placed or showed of it: (text, icon).
type History = Vec<Vec<(bool, bool)>>;

/// What [`run_every`] saw, per symbol in the frames' order.
struct Runs {
    /// What each pass placed.
    placed: History,
    /// What was shown right after each pass.
    shown: History,
    /// Parts shown without being placed (held), summed over the passes.
    held: usize,
}

/// Runs a pass every `every_ns`, each sorted by the priority contract (layer, here the id modulo `layers`; longest
/// placed first; id), and checks every pass against the model and what is shown for overlaps, right after the pass and
/// halfway to the next.
fn run_every(view: [f32; 2], passes: usize, every_ns: u64, layers: u32, frame: impl Fn(usize) -> Vec<Sym>) -> Runs {
    let mut placement = Placement::new();
    let mut runs = Runs { placed: Vec::new(), shown: Vec::new(), held: 0 };
    let mut last: HashMap<u32, Prev> = HashMap::new();
    for k in 0..passes {
        let syms = frame(k);
        runs.placed.resize(syms.len(), Vec::new());
        runs.shown.resize(syms.len(), Vec::new());
        let mut order: Vec<usize> = (0..syms.len()).collect();
        order.sort_by_key(|&i| {
            let id = syms[i].id;
            (id % layers, placement.placed_since(id).unwrap_or(u64::MAX), id)
        });
        let sorted: Vec<&Sym> = order.iter().map(|&i| &syms[i]).collect();
        let candidates: Vec<Candidate<'_>> = sorted.iter().map(|s| s.candidate()).collect();
        let now = k as u64 * every_ns;
        placement.place(&candidates, view, now);
        let results = placement.results();
        check_pass(&sorted, results, view, &|id| last.get(&id).copied().unwrap_or_default());
        runs.held += check_shown(&placement, &sorted, results, now);
        check_shown(&placement, &sorted, results, now + every_ns / 2);
        remember(&mut last, &sorted, results);
        for (&i, r) in order.iter().zip(results) {
            runs.placed[i].push((r.text, r.icon));
            let on = placement.shown(syms[i].id, now);
            runs.shown[i].push((on.text, on.icon));
        }
    }
    runs
}

/// [`run_every`] with a pass every 100 ms (while panning, the runtime places at most that often). Returns what each
/// pass placed.
fn run(view: [f32; 2], passes: usize, frame: impl Fn(usize) -> Vec<Sym>) -> History {
    run_every(view, passes, 100 * MS, 1, frame).placed
}

/// Picks one part of a history entry.
type Part = fn(&(bool, bool)) -> bool;

/// Picks the text's part and the icon's part of a history entry.
const PARTS: [Part; 2] = [|p| p.0, |p| p.1];

/// How many times a part changed.
fn toggles(parts: impl Iterator<Item = bool>) -> usize {
    let parts: Vec<bool> = parts.collect();
    parts.windows(2).filter(|w| w[0] != w[1]).count()
}

/// Whether a part, once shown and then hidden, never came back.
fn never_returns(parts: impl Iterator<Item = bool>) -> bool {
    let parts: Vec<bool> = parts.collect();
    match parts.windows(2).position(|w| w[0] && !w[1]) {
        Some(drop) => parts[drop + 1..].iter().all(|&p| !p),
        None => true,
    }
}

#[test]
fn panning_never_flickers() {
    // 800×600 px, panned 300 px left in 2.5-px steps. Content spans x 200..1600: nothing leaves the grid (x ≥ -100)
    // and everything east of it scrolls in. Nothing moves relative to anything else, so every part of every label
    // changes at most once (as it comes into range), and what was shown before the pan stays shown.
    let view = [800.0, 600.0];
    let base = scene(7, 900, [200.0, -40.0, 1600.0, 640.0], true, false);
    let history = run(view, 121, |k| base.iter().map(|s| s.translated([-2.5 * k as f32, 0.0])).collect());
    let (mut kept, mut entered) = (0, 0);
    for (s, h) in base.iter().zip(&history) {
        for part in PARTS {
            assert!(toggles(h.iter().map(part)) <= 1, "{s:?}: {h:?}");
            if part(&h[0]) {
                assert!(h.iter().all(part), "shown before the pan, then dropped: {s:?}: {h:?}");
            }
        }
        kept += usize::from(h[0] != (false, false));
        entered += usize::from(h[0] == (false, false) && h.iter().any(|p| *p != (false, false)));
    }
    assert!(kept > 100 && entered > 40, "a dense scene, and labels scroll in: {kept} kept, {entered} entered");
    assert!(history.iter().any(|h| h.iter().all(|p| *p == (false, false))), "and some never fit");
}

#[test]
fn sub_pixel_wobble_never_flickers() {
    // The camera settling: moving back and forth by fractions of a pixel changes nothing after the first pass.
    let base = scene(11, 500, [0.0, 0.0, 700.0, 600.0], true, false);
    let wobble = |k: usize| [0.125 * (k % 5) as f32 - 0.25, 0.375 * (k % 3) as f32 - 0.375];
    let history = run(VIEW, 40, |k| base.iter().map(|s| s.translated(wobble(k))).collect());
    for (s, h) in base.iter().zip(&history) {
        assert!(h.iter().all(|p| *p == h[0]), "{s:?}: {h:?}");
    }
}

#[test]
fn diagonal_pans_never_bring_labels_back() {
    // 1.5 px right and 1 px down per pass: labels leave on the right and bottom and enter on the left and top. A part
    // that was shown and then hidden (left the margin) never comes back, and while in range, nothing flickers.
    let base = scene(12, 600, [-400.0, -300.0, 450.0, 350.0], true, false);
    let history = run(VIEW, 80, |k| base.iter().map(|s| s.translated([1.5 * k as f32, k as f32])).collect());
    for (s, h) in base.iter().zip(&history) {
        assert!(never_returns(h.iter().map(|p| p.0)) && never_returns(h.iter().map(|p| p.1)), "{s:?}: {h:?}");
    }
}

/// Moves every anchor to `centre + (anchor − centre) × scale`, keeping each shape's size (labels keep their pixel size
/// as the map zooms). Zoom scenes are centred point labels, so the anchor is the centre of the first box.
fn zoomed(base: &[Sym], view: [f32; 2], scale: f64) -> Vec<Sym> {
    let c = [f64::from(view[0]) / 2.0, f64::from(view[1]) / 2.0];
    base.iter()
        .map(|s| {
            let Some(Text::Boxes(boxes)) = &s.text else { unreachable!("zoom scenes are point labels") };
            let a = [(boxes[0].min[0] + boxes[0].max[0]) / 2.0, (boxes[0].min[1] + boxes[0].max[1]) / 2.0];
            let to = |i: usize| (c[i] + (f64::from(a[i]) - c[i]) * scale) as f32 - a[i];
            s.translated([to(0), to(1)])
        })
        .collect()
}

fn in_range_at(s: &Sym, view: [f32; 2]) -> bool {
    let Some(Text::Boxes(boxes)) = &s.text else { unreachable!() };
    in_range(&boxes[0], view) && s.icon.is_none_or(|b| in_range(&b, view))
}

#[test]
fn zooming_in_never_flickers() {
    // Anchors spread from the centre (×1.01 per pass, to ×2) and pairs only ever move apart. So while a label is in
    // range, each part changes at most once (hidden to shown, as room opens up), and what was shown before the zoom
    // stays shown until it leaves the margin.
    let view = [800.0, 600.0];
    let base = scene(21, 1200, [-100.0, -100.0, 900.0, 700.0], false, true);
    let passes = 71;
    let history = run(view, passes, |k| zoomed(&base, view, 1.01f64.powi(k as i32)));
    let last = zoomed(&base, view, 1.01f64.powi(passes as i32 - 1));
    let (mut stayed, mut appeared) = (0, 0);
    for ((s, end), h) in base.iter().zip(&last).zip(&history) {
        for part in PARTS {
            assert!(never_returns(h.iter().map(part)), "{s:?}: {h:?}");
            // Moving outward, a label in range at the end was in range throughout.
            if in_range_at(end, view) {
                assert!(toggles(h.iter().map(part)) <= 1, "{s:?}: {h:?}");
                if part(&h[0]) {
                    assert!(h.iter().all(part), "{s:?} was dropped while zooming in: {h:?}");
                }
            }
        }
        if in_range_at(end, view) {
            stayed += usize::from(h[0].0);
            appeared += usize::from(!h[0].0 && h.iter().any(|p| p.0));
        }
    }
    assert!(stayed > 50 && appeared > 50, "{stayed} labels stayed, {appeared} appeared");
}

#[test]
fn zooming_out_hides_labels_only_when_crowded_out() {
    // Anchors converge on the centre (÷1.01 per pass, from ×2), so labels get crowded out; the model check in `run`
    // proves each one hidden was blocked by a label placed before it. A label crowded out by one that is itself
    // crowded out later may come back (a cascade, inherent in greedy placement: its spot is free again). That is the
    // only way back: whenever a hidden label reappears, a label overlapping it lost a part in that very pass.
    let view = [800.0, 600.0];
    let base = scene(22, 1200, [-100.0, -100.0, 900.0, 700.0], false, true);
    let frame = |k: usize| zoomed(&base, view, 2.0 / 1.01f64.powi(k as i32));
    let history = run(view, 71, frame);
    let (mut dropped, mut returned) = (0, 0);
    for (i, h) in history.iter().enumerate() {
        dropped += usize::from(h.windows(2).any(|w| w[0].0 && !w[1].0));
        returned += usize::from(!never_returns(h.iter().map(|p| p.0)));
        for k in 1..h.len() {
            let came_back = |part: usize| {
                let shown = |p: (bool, bool)| if part == 0 { p.0 } else { p.1 };
                !shown(h[k - 1]) && shown(h[k]) && h[..k - 1].iter().any(|&p| shown(p))
            };
            if !came_back(0) && !came_back(1) {
                continue;
            }
            let now = frame(k);
            let mine =
                now[i].shown(&SymbolPlacement { text: h[k].0, icon: h[k].1, variant: Some(0), ..Default::default() });
            let freed = history.iter().enumerate().any(|(j, other)| {
                let lost = SymbolPlacement {
                    text: other[k - 1].0 && !other[k].0,
                    icon: other[k - 1].1 && !other[k].1,
                    variant: Some(0),
                    ..Default::default()
                };
                j != i && now[j].shown(&lost).iter().any(|a| mine.iter().any(|b| a.hits(b)))
            });
            assert!(freed, "{:?} came back at pass {k} with nothing freeing its spot: {h:?}", now[i]);
        }
    }
    println!("zooming out: {dropped} labels crowded out, {returned} came back");
    assert!(dropped > 100, "labels get crowded out: {dropped}");
}

/// Turns every anchor about the viewport's centre by `angle` (radians), keeping each shape's size and orientation
/// (point labels stay upright as the map turns). Rotation scenes are centred point labels, like zoom scenes.
fn rotated(base: &[Sym], view: [f32; 2], angle: f64) -> Vec<Sym> {
    let c = [f64::from(view[0]) / 2.0, f64::from(view[1]) / 2.0];
    let (sin, cos) = angle.sin_cos();
    base.iter()
        .map(|s| {
            let Some(Text::Boxes(boxes)) = &s.text else { unreachable!("rotation scenes are point labels") };
            let a = [0, 1].map(|i| f64::from(boxes[0].min[i] + boxes[0].max[i]) / 2.0 - c[i]);
            let to = [c[0] + a[0] * cos - a[1] * sin, c[1] + a[0] * sin + a[1] * cos];
            s.translated([(to[0] - c[0] - a[0]) as f32, (to[1] - c[1] - a[1]) as f32])
        })
        .collect()
}

/// Whether the symbol's first text box is on screen.
fn on_screen(s: &Sym, view: [f32; 2]) -> bool {
    let Some(Text::Boxes(boxes)) = &s.text else { unreachable!() };
    let b = boxes[0];
    b.max[0] > 0.0 && b.min[0] < view[0] && b.max[1] > 0.0 && b.min[1] < view[1]
}

/// What happened to shown parts over a run of passes.
#[derive(Debug)]
struct Blinks {
    /// Times a part stopped being shown while its symbol was on screen,
    hidden: usize,
    /// of which after being shown for less than [`MIN_SHOWN_NS`],
    under_min_shown: usize,
    /// of which for at most 3 frames.
    three_frames: usize,
    /// Parts shown without being placed (held), summed over the passes.
    held: usize,
}

/// Runs a pass every frame (16 ms) over `frame` (`run_every` checks that shown labels never overlap) and counts how
/// shown parts were hidden.
fn blinks(view: [f32; 2], layers: u32, frame: impl Fn(usize) -> Vec<Sym>) -> Blinks {
    let runs = run_every(view, 125, 16 * MS, layers, &frame);
    let mut out = Blinks { hidden: 0, under_min_shown: 0, three_frames: 0, held: runs.held };
    for (i, h) in runs.shown.iter().enumerate() {
        for part in PARTS {
            let mut since = None;
            for (k, p) in h.iter().enumerate() {
                match (part(p), since) {
                    (true, None) => since = Some(k),
                    (false, Some(start)) => {
                        since = None;
                        if on_screen(&frame(k)[i], view) {
                            out.hidden += 1;
                            out.under_min_shown += usize::from(((k - start) as u64) * 16 * MS < MIN_SHOWN_NS);
                            out.three_frames += usize::from(k - start <= 3);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    out
}

#[test]
fn rotating_and_zooming_every_frame_never_show_overlaps() {
    // The runtime places every frame while the camera rotates or zooms, and labels move relative to each other every
    // frame. What is shown must still never overlap, at any instant (checked in `run_every`), with one layer or with
    // three (where higher layers displace labels already shown, which are then held until the newcomer is shown).
    // 2 s at 60 fps: turning 1° per frame, or zooming out by 0.4 % per frame.
    let view = [800.0, 600.0];
    let base = scene(24, 700, [-150.0, -250.0, 950.0, 850.0], false, true);
    for layers in [1, 3] {
        let turning = blinks(view, layers, |k| rotated(&base, view, (k as f64).to_radians()));
        let zooming = blinks(view, layers, |k| zoomed(&base, view, 1.8 / 1.004f64.powi(k as i32)));
        println!("{layers} layer(s): rotating {turning:?}, zooming out {zooming:?}");
        assert!(turning.hidden > 50 && zooming.hidden > 50, "labels do get displaced");
        if layers > 1 {
            assert!(turning.held > 0 && zooming.held > 0, "and some are held first");
        }
    }
}

#[test]
fn passes_are_deterministic() {
    let scenes: Vec<Vec<Sym>> =
        (0..6).map(|k| scene(31 + k, 400, [-150.0, -150.0, 550.0, 450.0], true, false)).collect();
    let run = |warmup: bool| {
        let mut p = Placement::new();
        if warmup {
            // Unrelated ids seen and forgotten first: a different hash map history, the same results.
            let other: Vec<Sym> = (0..3000).map(|i| Sym::text(200_000 + i, bx(0.0, 0.0, 10.0, 10.0))).collect();
            place(&mut p, &other, 0);
            place(&mut p, &[], 2 * FORGET_AFTER_NS);
            place(&mut p, &[], 4 * FORGET_AFTER_NS);
            assert!(p.is_empty());
        }
        let mut out = Vec::new();
        for (k, syms) in scenes.iter().chain(&scenes).enumerate() {
            let t = 10 * FORGET_AFTER_NS + k as u64 * 70 * MS;
            let results = place(&mut p, syms, t);
            let opacities: Vec<SymbolOpacity> = syms.iter().map(|s| p.opacity(s.id, t + 30 * MS)).collect();
            let variants: Vec<Option<usize>> = syms.iter().map(|s| p.variant(s.id)).collect();
            out.push((results, opacities, variants, p.is_fading(t + 150 * MS), p.len()));
        }
        out
    };
    let a = run(false);
    assert_eq!(a, run(false));
    // Pass numbers differ after the warmup, but only their order matters: everything else is identical.
    assert_eq!(a, run(true));
}

fn arb_box() -> impl Strategy<Value = CollisionBox> {
    (-250.0f32..650.0, -250.0f32..550.0, 0.0f32..120.0, 0.0f32..40.0).prop_map(|(x, y, w, h)| bx(x, y, x + w, y + h))
}

fn arb_line() -> impl Strategy<Value = Vec<CollisionCircle>> {
    (-250.0f32..650.0, -250.0f32..550.0, 0.0f32..6.3, 0usize..10, 0.0f32..12.0).prop_map(|(x, y, a, n, r)| {
        (0..n).map(|k| circle(x + k as f32 * 2.0 * r * a.cos(), y + k as f32 * 2.0 * r * a.sin(), r)).collect()
    })
}

fn arb_sym(id: u32) -> impl Strategy<Value = Sym> {
    let text = prop_oneof![
        1 => Just(None),
        3 => prop::collection::vec(arb_box(), 0..5).prop_map(|b| Some(Text::Boxes(b))),
        2 => arb_line().prop_map(|c| Some(Text::Circles(c))),
    ];
    (text, prop::option::weighted(0.4, arb_box()), 0u8..20).prop_map(move |(text, icon, flags)| Sym {
        id,
        text,
        icon,
        // Mostly symbols that collide normally; now and then an obstacle (a marker), wherever it comes.
        allow_overlap: flags == 0 || flags == 2,
        ignore_placement: flags == 1,
        optional: flags >= 10,
        obstacle: flags == 2 || flags == 3,
    })
}

/// Up to 60 symbols; ids mostly distinct, some repeated.
fn arb_scene() -> impl Strategy<Value = Vec<Sym>> {
    (1usize..60)
        .prop_flat_map(|n| (0..n as u32).map(|i| arb_sym(if i % 13 == 12 { i / 2 } else { i })).collect::<Vec<_>>())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Every pass matches the brute-force model (so placed symbols never overlap anything placed before them
    /// unless allowed, and nothing that fits is left out), and so does a second pass, in another order, that starts
    /// from the first pass's state and a scene that moved.
    #[test]
    fn placed_symbols_never_overlap(syms in arb_scene(), seed in any::<u64>(), shift in (-30.0f32..30.0, -30.0f32..30.0)) {
        let mut p = Placement::new();
        let first = place(&mut p, &syms, 0);
        check_pass(&syms.iter().collect::<Vec<_>>(), &first, VIEW, &first_pass);
        // The previous pass as the next one sees it.
        let mut last: HashMap<u32, Prev> = HashMap::new();
        remember(&mut last, &syms.iter().collect::<Vec<_>>(), &first);
        let moved: Vec<Sym> = syms.iter().map(|s| s.translated([shift.0, shift.1])).collect();
        let mut shuffled: Vec<&Sym> = moved.iter().collect();
        let mut rng = Rng(seed);
        for i in (1..shuffled.len()).rev() {
            shuffled.swap(i, (rng.next() % (i as u64 + 1)) as usize);
        }
        let candidates: Vec<Candidate<'_>> = shuffled.iter().map(|s| s.candidate()).collect();
        p.place(&candidates, VIEW, 50 * MS);
        check_pass(&shuffled, p.results(), VIEW, &|id| last.get(&id).copied().unwrap_or_default());
    }

    /// What is shown never overlaps, and text is never shown without its icon, at any instant: over passes at random
    /// intervals that move and reshuffle the scene (so labels are displaced, held, resumed and committed to), checked
    /// at each pass and at instants up to the next one, on both sides of the delays ending. Every pass also matches the
    /// brute-force model.
    #[test]
    fn shown_symbols_never_overlap(
        syms in arb_scene(),
        seed in any::<u64>(),
        steps in prop::collection::vec((-40.0f32..40.0, -40.0f32..40.0, 1u64..400), 1..10),
    ) {
        let mut p = Placement::new();
        let mut rng = Rng(seed);
        let mut last: HashMap<u32, Prev> = HashMap::new();
        let (mut now, mut offset) = (0, [0.0f32; 2]);
        for (dx, dy, gap_ms) in steps {
            let moved: Vec<Sym> = syms.iter().map(|s| s.translated(offset)).collect();
            let mut order: Vec<&Sym> = moved.iter().collect();
            for i in (1..order.len()).rev() {
                order.swap(i, (rng.next() % (i as u64 + 1)) as usize);
            }
            let candidates: Vec<Candidate<'_>> = order.iter().map(|s| s.candidate()).collect();
            p.place(&candidates, VIEW, now);
            let results = p.results();
            check_pass(&order, results, VIEW, &|id| last.get(&id).copied().unwrap_or_default());
            remember(&mut last, &order, results);
            let next = now + gap_ms * MS;
            for at in [0, 1, 100 * MS, SHOW_DELAY_NS - 1, SHOW_DELAY_NS, 200 * MS, 390 * MS].map(|d| now + d) {
                if at < next {
                    check_shown(&p, &order, results, at);
                }
            }
            (now, offset) = (next, [offset[0] + dx, offset[1] + dy]);
        }
    }
}
