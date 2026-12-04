//! The location puck (`docs/PLAN.md` §4.8, §4.13): where the user is, drawn by the engine in the map's own frame,
//! above every label and below the app's markers.
//!
//! The app (or an SDK's location provider) sets the location with [`Map::set_location`](crate::Map::set_location) and
//! the puck's look with [`Map::set_puck_style`](crate::Map::set_puck_style). Level's own puck is only a fallback: a
//! dot with a ring and a halo, an accuracy circle in metres lying flat on the map, and a heading cone. The app picks
//! every colour and size, and its own icons replace the dot and the cone.
//!
//! **Gliding.** A location set with [`animated`](Location::animated) glides from where the puck is shown to the new
//! location over [`GLIDE_NS`]: the position (in Mercator, the short way round the world), the accuracy and the heading
//! (the short way round) each follow a cubic that starts at the shown value with the shown speed and comes to rest on
//! the new value. From rest that is an ease in and out; a location that arrives mid-glide carries the motion on without
//! a jolt. The first location, and one set without animation, show at once, and so does a heading or an accuracy that
//! comes or goes.

use std::sync::Arc;

use level_geo::{LngLat, MercatorPoint, shortest_angle_delta, wrap_degrees};

/// How long a location glides.
pub const GLIDE_NS: u64 = 500_000_000;

/// Where the user is, for the location puck.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Location {
    /// Where the user is.
    pub position: LngLat,
    /// How far off the position may be, in metres: the radius of the accuracy circle. `None` (or a value that isn't
    /// positive) draws no circle.
    pub accuracy: Option<f64>,
    /// Degrees clockwise from true north that the user faces or moves. `None` draws no heading.
    pub heading: Option<f64>,
    /// The puck glides here from where it is shown (see the [module docs](self)) rather than jumping.
    pub animated: bool,
}

impl Location {
    /// At `position`, without accuracy or heading, gliding there.
    pub fn new(position: LngLat) -> Self {
        Self { position, accuracy: None, heading: None, animated: true }
    }

    /// The location as the puck uses it: accuracy only if positive, heading only if finite; `None` if the position
    /// isn't finite.
    fn sanitized(self) -> Option<Self> {
        self.position.is_finite().then(|| Self {
            position: self.position.sanitized(),
            accuracy: self.accuracy.filter(|a| a.is_finite() && *a > 0.0),
            heading: self.heading.filter(|h| h.is_finite()),
            animated: self.animated,
        })
    }
}

/// How the location puck looks. Colours are sRGB 0–1 with straight alpha; sizes are logical px (dp, pt). The default
/// is Level's own puck, a blue dot.
#[derive(Clone, Debug, PartialEq)]
pub struct PuckStyle {
    /// The dot's colour; it also tints an SDF [`dot_icon`](Self::dot_icon).
    pub dot_color: [f32; 4],
    /// The dot's radius, inside the ring.
    pub dot_radius: f32,
    /// The ring around the dot.
    pub ring_color: [f32; 4],
    /// How wide the ring is, outside the dot's radius.
    pub ring_width: f32,
    /// A soft glow (or shadow) around the ring.
    pub halo_color: [f32; 4],
    /// How far past the ring the halo reaches, about: it's the ring's disc blurred by a Gaussian of σ = half this.
    pub halo_width: f32,
    /// The accuracy circle's fill.
    pub accuracy_fill: [f32; 4],
    /// The line along the accuracy circle's edge (centred on it).
    pub accuracy_stroke: [f32; 4],
    /// How wide that line is.
    pub accuracy_stroke_width: f32,
    /// The heading cone's colour at the dot (it fades out towards its end); it also tints an SDF
    /// [`heading_icon`](Self::heading_icon).
    pub heading_color: [f32; 4],
    /// How far the cone reaches from the location.
    pub heading_length: f32,
    /// How wide the cone is, in degrees.
    pub heading_spread: f32,
    /// An icon registered with the engine to draw in place of the dot, ring and halo: upright, centred on the location.
    /// Until an icon of that name is registered, nothing is drawn there.
    pub dot_icon: Option<Arc<str>>,
    /// An icon registered with the engine to draw in place of the heading cone: centred on the location and turned so
    /// that its top points along the heading. Until an icon of that name is registered, nothing is drawn there.
    pub heading_icon: Option<Arc<str>>,
}

/// Level's puck blue.
const BLUE: [f32; 3] = [0.122, 0.435, 0.922];

impl Default for PuckStyle {
    fn default() -> Self {
        let [r, g, b] = BLUE;
        Self {
            dot_color: [r, g, b, 1.0],
            dot_radius: 6.0,
            ring_color: [1.0, 1.0, 1.0, 1.0],
            ring_width: 2.5,
            halo_color: [0.0, 0.0, 0.0, 0.3],
            halo_width: 4.0,
            accuracy_fill: [r, g, b, 0.12],
            accuracy_stroke: [r, g, b, 0.4],
            accuracy_stroke_width: 1.0,
            heading_color: [r, g, b, 0.5],
            heading_length: 48.0,
            heading_spread: 60.0,
            dot_icon: None,
            heading_icon: None,
        }
    }
}

/// What the puck shows in a frame.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PuckFrame {
    /// Where the puck is (longitude wrapped).
    pub position: LngLat,
    /// Metres.
    pub accuracy: Option<f64>,
    /// Degrees clockwise from north, in `[-180, 180)`.
    pub heading: Option<f64>,
    pub style: Arc<PuckStyle>,
}

/// The values a glide moves: Mercator x (unwrapped) and y, the accuracy in metres and the heading in degrees
/// (unwrapped), the last two where the puck shows them.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Values {
    x: f64,
    y: f64,
    accuracy: Option<f64>,
    heading: Option<f64>,
}

impl Values {
    fn of(location: &Location) -> Self {
        let m = location.position.to_mercator();
        Self { x: m.x, y: m.y, accuracy: location.accuracy, heading: location.heading }
    }
}

/// Per nanosecond, for each of [`Values`]' numbers (0 for one that isn't shown).
type Speeds = [f64; 4];

/// A glide under way: where it started, when, and how fast the puck was moving then.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Glide {
    start_ns: u64,
    from: Values,
    speed: Speeds,
}

/// A map's puck: the location as last set, the glide towards it, and the style. Shared by the map's handle and the GPU
/// thread (in [`Control`](crate::control::Control)).
#[derive(Clone, Debug, Default)]
pub(crate) struct Puck {
    location: Option<Location>,
    /// Where the puck comes to rest: the location's values, unwrapped to be nearest to where it glides from.
    target: Option<Values>,
    glide: Option<Glide>,
    style: Arc<PuckStyle>,
}

/// The cubic from `from` with `speed` (per ns) at rest on `to` after [`GLIDE_NS`], at `s` (0–1) of the way: the value
/// and its speed per ns.
fn hermite(from: f64, speed: f64, to: f64, s: f64) -> (f64, f64) {
    let duration = GLIDE_NS as f64;
    let (s2, s3) = (s * s, s * s * s);
    let value =
        (2.0 * s3 - 3.0 * s2 + 1.0) * from + (s3 - 2.0 * s2 + s) * duration * speed + (3.0 * s2 - 2.0 * s3) * to;
    let rate = (6.0 * s2 - 6.0 * s) * from + (3.0 * s2 - 4.0 * s + 1.0) * duration * speed + (6.0 * s - 6.0 * s2) * to;
    (value, rate / duration)
}

impl Puck {
    /// Shows `location` from `now_ns` (see [`Map::set_location`](crate::Map::set_location)), or hides the puck.
    pub(crate) fn set(&mut self, location: Option<Location>, now_ns: u64) {
        let location = location.and_then(Location::sanitized);
        let shown = self.at(now_ns);
        self.location = location;
        let Some(location) = location else {
            self.target = None;
            self.glide = None;
            return;
        };
        let mut to = Values::of(&location);
        match shown {
            Some((from, speed)) if location.animated => {
                // The nearest copy of the world, and the short way round.
                to.x += (from.x - to.x).round();
                if let (Some(from), Some(heading)) = (from.heading, to.heading) {
                    to.heading = Some(from + shortest_angle_delta(from, heading));
                }
                self.glide = Some(Glide { start_ns: now_ns, from, speed });
            }
            _ => self.glide = None,
        }
        self.target = Some(to);
    }

    /// The location as last set.
    pub(crate) fn location(&self) -> Option<Location> {
        self.location
    }

    pub(crate) fn set_style(&mut self, style: PuckStyle) {
        if *self.style != style {
            self.style = Arc::new(style);
        }
    }

    pub(crate) fn style(&self) -> &PuckStyle {
        &self.style
    }

    /// Where the puck is at `time_ns`, and how fast it moves: `None` while it's hidden.
    fn at(&self, time_ns: u64) -> Option<(Values, Speeds)> {
        let to = self.target?;
        let Some(glide) = self.glide else { return Some((to, [0.0; 4])) };
        let elapsed = time_ns.saturating_sub(glide.start_ns);
        if elapsed >= GLIDE_NS {
            return Some((to, [0.0; 4]));
        }
        let s = elapsed as f64 / GLIDE_NS as f64;
        let [vx, vy, va, vh] = glide.speed;
        let (x, sx) = hermite(glide.from.x, vx, to.x, s);
        let (y, sy) = hermite(glide.from.y, vy, to.y, s);
        // An accuracy or heading that came with this location shows at once.
        let pair = |from: Option<f64>, speed: f64, to: Option<f64>| match (from, to) {
            (Some(from), Some(to)) => {
                let (value, rate) = hermite(from, speed, to, s);
                (Some(value), rate)
            }
            (_, to) => (to, 0.0),
        };
        let (accuracy, sa) = pair(glide.from.accuracy, va, to.accuracy);
        let (heading, sh) = pair(glide.from.heading, vh, to.heading);
        // A glide can overshoot towards 0 when it carries a fast shrink on; the circle doesn't turn inside out.
        let accuracy = accuracy.map(|a| a.max(0.0));
        Some((Values { x, y, accuracy, heading }, [sx, sy, sa, sh]))
    }

    /// The puck is still gliding at `time_ns`: the map wants frames.
    pub(crate) fn gliding(&self, time_ns: u64) -> bool {
        self.target.is_some() && self.glide.is_some_and(|g| time_ns.saturating_sub(g.start_ns) < GLIDE_NS)
    }

    /// What the puck shows at `time_ns`, or `None` while it's hidden.
    pub(crate) fn frame(&self, time_ns: u64) -> Option<PuckFrame> {
        let (values, _) = self.at(time_ns)?;
        Some(PuckFrame {
            position: MercatorPoint::new(values.x, values.y).to_lng_lat().wrapped(),
            accuracy: values.accuracy,
            heading: values.heading.map(wrap_degrees),
            style: self.style.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    const T0: u64 = 10_000 * MS;

    fn at(lng: f64, lat: f64) -> Location {
        Location::new(LngLat::new(lng, lat))
    }

    fn shown(puck: &Puck, time_ns: u64) -> PuckFrame {
        puck.frame(time_ns).expect("shown")
    }

    fn near(a: f64, b: f64, tolerance: f64) -> bool {
        (a - b).abs() <= tolerance
    }

    #[test]
    fn the_first_location_and_unanimated_ones_show_at_once() {
        let mut puck = Puck::default();
        assert!(puck.frame(T0).is_none(), "hidden until a location comes");
        puck.set(Some(at(-122.68, 45.52)), T0);
        let p = shown(&puck, T0).position;
        assert!(near(p.lng, -122.68, 1e-9) && near(p.lat, 45.52, 1e-9), "{p:?}");
        assert!(!puck.gliding(T0));
        let jump = Location { animated: false, ..at(-122.60, 45.50) };
        puck.set(Some(jump), T0 + MS);
        let p = shown(&puck, T0 + MS).position;
        assert!(near(p.lng, -122.60, 1e-9) && near(p.lat, 45.50, 1e-9), "{p:?}");
        assert!(!puck.gliding(T0 + MS));
        puck.set(None, T0 + 2 * MS);
        assert!(puck.frame(T0 + 2 * MS).is_none());
        assert_eq!(puck.location(), None);
        // Not finite: hidden too.
        puck.set(Some(at(f64::NAN, 1.0)), T0);
        assert!(puck.frame(T0).is_none());
    }

    #[test]
    fn a_glide_eases_from_rest_to_rest_in_500_ms() {
        let mut puck = Puck::default();
        puck.set(Some(at(0.0, 0.0)), T0);
        puck.set(Some(at(1.0, 0.0)), T0);
        assert!(puck.gliding(T0));
        let lng = |t: u64| shown(&puck, T0 + t).position.lng;
        assert!(near(lng(0), 0.0, 1e-12));
        // Smoothstep: 3s² − 2s³.
        for (t, s) in [(50, 0.1), (125, 0.25), (250, 0.5), (400, 0.8)] {
            let expected = 3.0 * s * s - 2.0 * s * s * s;
            assert!(near(lng(t * MS), expected, 1e-9), "{t} ms: {} vs {expected}", lng(t * MS));
        }
        assert!(near(lng(500 * MS), 1.0, 1e-9));
        assert_eq!(lng(500 * MS), lng(900 * MS), "at rest");
        assert!(!puck.gliding(T0 + 500 * MS) && puck.gliding(T0 + 499 * MS));
        // A frame timed before the glide started shows where it starts.
        assert!(near(shown(&puck, T0 - 5 * MS).position.lng, 0.0, 1e-12));
        assert_eq!(puck.location(), Some(at(1.0, 0.0)));
    }

    #[test]
    fn a_location_mid_glide_carries_the_motion_on() {
        let mut puck = Puck::default();
        puck.set(Some(at(0.0, 0.0)), T0);
        puck.set(Some(at(1.0, 0.0)), T0);
        let mid = T0 + 200 * MS;
        let (before, speed) = puck.at(mid).unwrap();
        puck.set(Some(at(2.0, 0.0)), mid);
        let (after, carried) = puck.at(mid).unwrap();
        // No jump and no jolt: the same place and speed.
        assert_eq!(before.x, after.x);
        assert!(speed[0] > 0.0 && (carried[0] - speed[0]).abs() < speed[0] * 1e-12, "{speed:?} {carried:?}");
        // Moving on, it keeps its speed a moment later, and comes to rest on the new location.
        let (_, next) = puck.at(mid + MS).unwrap();
        assert!((next[0] - speed[0]).abs() < speed[0] * 0.02, "{} vs {}", next[0], speed[0]);
        let end = puck.at(mid + GLIDE_NS).unwrap().0;
        assert!(near(MercatorPoint::new(end.x, end.y).to_lng_lat().lng, 2.0, 1e-9));
        // Every step on the way is forward, and the speed changes smoothly (60 Hz frames).
        let mut last = before.x;
        for frame in 1..=40 {
            let x = puck.at(mid + frame * 16 * MS).unwrap().0.x;
            assert!(x >= last, "frame {frame}");
            last = x;
        }
    }

    #[test]
    fn headings_turn_the_short_way_round() {
        let mut puck = Puck::default();
        let with = |heading: f64| Location { heading: Some(heading), ..at(10.0, 20.0) };
        puck.set(Some(with(350.0)), T0);
        assert_eq!(shown(&puck, T0).heading, Some(-10.0));
        puck.set(Some(with(10.0)), T0);
        // Through north, not back round through south.
        let mid = shown(&puck, T0 + 250 * MS).heading.unwrap();
        assert!(near(mid, 0.0, 1e-9), "{mid}");
        for t in (0..=500).step_by(20) {
            let h = shown(&puck, T0 + t * MS).heading.unwrap();
            assert!((-10.0 - 1e-9..=10.0 + 1e-9).contains(&h), "{t} ms: {h}");
        }
        assert_eq!(shown(&puck, T0 + 500 * MS).heading, Some(10.0));
        // A heading that comes or goes shows or hides at once; so does an accuracy.
        puck.set(Some(at(10.0, 20.0)), T0 + 600 * MS);
        assert_eq!(shown(&puck, T0 + 601 * MS).heading, None);
        puck.set(Some(Location { accuracy: Some(30.0), ..with(90.0) }), T0 + 700 * MS);
        let frame = shown(&puck, T0 + 701 * MS);
        assert_eq!((frame.heading, frame.accuracy), (Some(90.0), Some(30.0)));
        // An accuracy glides like the rest, and one that isn't positive is none.
        puck.set(Some(Location { accuracy: Some(10.0), ..with(90.0) }), T0 + 800 * MS);
        let accuracy = shown(&puck, T0 + 1050 * MS).accuracy.unwrap();
        assert!(near(accuracy, 20.0, 1e-9), "{accuracy}");
        puck.set(Some(Location { accuracy: Some(-1.0), ..with(90.0) }), T0 + 900 * MS);
        assert_eq!(shown(&puck, T0 + 901 * MS).accuracy, None);
    }

    #[test]
    fn glides_take_the_short_way_round_the_world() {
        let mut puck = Puck::default();
        puck.set(Some(at(179.0, 0.0)), T0);
        puck.set(Some(at(-179.0, 0.0)), T0);
        // Half way it's at the antimeridian, not at Greenwich.
        let lng = shown(&puck, T0 + 250 * MS).position.lng;
        assert!(near(lng.abs(), 180.0, 1e-6), "{lng}");
        for t in (0..=500).step_by(25) {
            let lng = shown(&puck, T0 + t * MS).position.lng;
            assert!(lng.abs() >= 179.0 - 1e-9, "{t} ms: {lng}");
            assert!((-180.0..180.0).contains(&lng), "wrapped: {lng}");
        }
        assert!(near(shown(&puck, T0 + 500 * MS).position.lng, -179.0, 1e-9));
    }

    #[test]
    fn styles_are_kept_until_they_change() {
        let mut puck = Puck::default();
        puck.set(Some(at(0.0, 0.0)), T0);
        let first = shown(&puck, T0).style;
        puck.set_style(PuckStyle::default());
        assert!(Arc::ptr_eq(&first, &shown(&puck, T0).style), "the same style isn't copied again");
        let red = PuckStyle { dot_color: [1.0, 0.0, 0.0, 1.0], dot_icon: Some("me".into()), ..PuckStyle::default() };
        puck.set_style(red.clone());
        assert_eq!(*shown(&puck, T0).style, red);
        assert_eq!(*puck.style(), red);
    }
}
