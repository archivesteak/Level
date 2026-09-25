//! The raw-touch gesture recogniser (Android, desktop).

use std::time::Duration;

use glam::DVec2;
use smallvec::SmallVec;

use super::{
    GestureConfig, GestureEvent, GestureEvents, PITCH_DEGREES_PER_PX, Pointer, QuickZoomTracker, TouchEvent, TouchKind,
};
use crate::math::finite_point;
use crate::velocity::VelocityTracker;

/// Pointers beyond this many are ignored.
const MAX_POINTERS: usize = 10;

/// Below this span (logical px) pinch and rotation are undefined, so they are not measured.
const MIN_SPAN: f64 = 1.0;

fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

fn mean(points: impl ExactSizeIterator<Item = DVec2>) -> DVec2 {
    let n = points.len().max(1) as f64;
    points.fold(DVec2::ZERO, |sum, p| sum + p) / n
}

/// Twice the mean distance from the centroid: the distance between the fingers when there are two.
fn span(points: &[DVec2], centroid: DVec2) -> f64 {
    2.0 * points.iter().map(|p| p.distance(centroid)).sum::<f64>() / points.len().max(1) as f64
}

#[derive(Clone, Copy, Debug)]
struct Tracked {
    id: u32,
    position: DVec2,
    /// Where it went down.
    down: DVec2,
    /// Where it was when the pointer set last changed (pinch, rotation and pitch baselines).
    base: DVec2,
    /// Furthest distance from `down` so far.
    travel: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// One pointer, still within the touch slop: may become a tap, long press, double tap, drag or quick zoom.
    Pressed,
    /// Transform gestures (pan, pinch, rotate, pitch) may be engaged.
    Transform,
    /// One-finger zoom after double-tap-and-drag.
    QuickZoom,
    /// After a long press: nothing more until every pointer is up.
    Consumed,
}

#[derive(Clone, Copy, Debug)]
struct PendingTap {
    position: DVec2,
    up_time: u64,
}

/// Continuous changes accumulated over one input event.
#[derive(Clone, Copy, Debug, Default)]
struct Deltas {
    pan: DVec2,
    zoom: f64,
    rotate: f64,
    pitch: f64,
    quick: f64,
}

/// State while at least one pointer is down.
#[derive(Clone, Debug)]
struct Session {
    mode: Mode,
    pointers: SmallVec<[Tracked; 4]>,
    start: u64,
    last_sample: u64,
    max_pointers: usize,
    /// Position of the first tap when this press may complete a double tap.
    first_tap: Option<DVec2>,
    two_finger_tap: bool,
    two_finger_focus: Option<DVec2>,
    pan: bool,
    pinch: bool,
    rotate: bool,
    pitch: bool,
    /// Actual centroid of the pointers.
    centroid: DVec2,
    /// A virtual focus that moves with the centroid of the pointers common to consecutive samples, so it never
    /// jumps when pointers come and go: drives pan slop and pan velocity.
    focus: DVec2,
    focus_origin: DVec2,
    /// Accumulated `log₂` span and rotation (degrees), continuous across pointer changes.
    log_span: f64,
    angle: f64,
    baseline_span: f64,
    angle_origin: f64,
    quick: QuickZoomTracker,
    quick_anchor: DVec2,
    quick_value: f64,
    deltas: Deltas,
    velocity: [VelocityTracker; 2],
    zoom_velocity: VelocityTracker,
    rotation_velocity: VelocityTracker,
    quick_velocity: VelocityTracker,
}

/// Recognises map gestures from raw touch events: pan, pinch, rotation, pitch, taps, double taps, two-finger taps,
/// long presses and one-finger (double-tap-and-drag) zoom, with release velocities.
///
/// Feed every event to [`handle`](Self::handle), and call [`poll`](Self::poll) when
/// [`next_deadline`](Self::next_deadline) passes (long press and confirmed single tap are time-based). The
/// recogniser is total: inconsistent streams (a `Move` for unknown pointers, a `Down` without an `Up`, NaN
/// coordinates, time going backwards) are absorbed without panicking, and every reported value is finite.
#[derive(Clone, Debug)]
pub struct GestureRecognizer {
    config: GestureConfig,
    session: Option<Session>,
    pending_tap: Option<PendingTap>,
    last_time: u64,
}

impl Default for GestureRecognizer {
    fn default() -> Self {
        Self::new(GestureConfig::default())
    }
}

impl GestureRecognizer {
    /// A recogniser with the given (sanitised) configuration.
    #[must_use]
    pub fn new(config: GestureConfig) -> Self {
        Self { config: config.sanitized(), session: None, pending_tap: None, last_time: 0 }
    }

    /// The configuration in use.
    #[must_use]
    pub fn config(&self) -> &GestureConfig {
        &self.config
    }

    /// Replaces the configuration (sanitised). Thresholds apply from the next event; an engaged gesture stays
    /// engaged.
    pub fn set_config(&mut self, config: GestureConfig) {
        self.config = config.sanitized();
    }

    /// Whether any pointer is down.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.session.is_some()
    }

    /// Number of pointers down.
    #[must_use]
    pub fn pointer_count(&self) -> usize {
        self.session.as_ref().map_or(0, |s| s.pointers.len())
    }

    /// Forgets all state without reporting anything.
    pub fn reset(&mut self) {
        self.session = None;
        self.pending_tap = None;
    }

    /// When [`poll`](Self::poll) next has something to report (a long press or a confirmed tap), in nanoseconds.
    #[must_use]
    pub fn next_deadline(&self) -> Option<u64> {
        let tap =
            self.pending_tap.map(|p| p.up_time.saturating_add(nanos(self.config.double_tap_timeout)).saturating_add(1));
        let long_press = self.session.as_ref().and_then(|s| s.long_press_deadline(&self.config));
        match (tap, long_press) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Reports time-based gestures due at `now_ns`: a long press, or a single tap once the double-tap timeout has
    /// passed.
    #[must_use = "the events report taps and long presses"]
    pub fn poll(&mut self, now_ns: u64) -> GestureEvents {
        let mut out = GestureEvents::new();
        self.run_timers(now_ns, &mut out);
        out
    }

    /// Processes one touch event.
    #[must_use = "the events are the recognised gestures"]
    pub fn handle(&mut self, event: &TouchEvent<'_>) -> GestureEvents {
        let mut out = GestureEvents::new();
        let t = event.time_ns.max(self.last_time);
        self.last_time = t;
        self.run_timers(t, &mut out);
        let config = self.config;
        match event.kind {
            TouchKind::Down => self.begin(event, t, &mut out),
            TouchKind::PointerDown if self.session.is_none() => self.begin(event, t, &mut out),
            TouchKind::Cancel => {
                if let Some(mut session) = self.session.take() {
                    session.cancel(&mut out);
                }
                self.pending_tap = None;
            }
            TouchKind::PointerDown | TouchKind::Move | TouchKind::PointerUp | TouchKind::Up => {
                let Some(session) = self.session.as_mut() else { return out };
                match event.kind {
                    TouchKind::PointerDown => session.pointer_down(event, t, &config, &mut out),
                    TouchKind::Move => session.moved(event, t, &config, &mut out),
                    TouchKind::PointerUp => session.pointer_up(event, t, &config, &mut out),
                    _ => {
                        self.pending_tap = session.up(event, t, &config, &mut out);
                        self.session = None;
                    }
                }
            }
        }
        out
    }

    fn run_timers(&mut self, now: u64, out: &mut GestureEvents) {
        if let Some(p) = self.pending_tap
            && now.saturating_sub(p.up_time) > nanos(self.config.double_tap_timeout)
        {
            out.push(GestureEvent::Tap { position: p.position });
            self.pending_tap = None;
        }
        if let Some(session) = self.session.as_mut() {
            session.long_press_check(now, &self.config, out);
        }
    }

    fn begin(&mut self, event: &TouchEvent<'_>, t: u64, out: &mut GestureEvents) {
        if let Some(mut stale) = self.session.take() {
            // A new first pointer without an `Up`: the old gesture was lost.
            stale.cancel(out);
        }
        let mut pointers: SmallVec<[Tracked; 4]> = SmallVec::new();
        for p in event.pointers {
            if pointers.len() < MAX_POINTERS
                && !pointers.iter().any(|q| q.id == p.id)
                && let Some(position) = finite_point(p.position())
            {
                pointers.push(Tracked { id: p.id, position, down: position, base: position, travel: 0.0 });
            }
        }
        let Some(first) = pointers.first().map(|p| p.position) else { return };
        let c = &self.config;
        let mut first_tap = None;
        if let Some(pending) = self.pending_tap.take() {
            let dt = t.saturating_sub(pending.up_time);
            let waits = c.enabled.double_tap_zoom || c.enabled.quick_zoom;
            if waits
                && pointers.len() == 1
                && dt >= nanos(c.double_tap_min_time)
                && dt <= nanos(c.double_tap_timeout)
                && first.distance(pending.position) <= c.double_tap_slop
            {
                first_tap = Some(pending.position);
            } else {
                out.push(GestureEvent::Tap { position: pending.position });
            }
        }
        self.session = Some(Session::new(t, pointers, first_tap));
    }
}

impl Session {
    fn new(t: u64, pointers: SmallVec<[Tracked; 4]>, first_tap: Option<DVec2>) -> Self {
        let centroid = mean(pointers.iter().map(|p| p.position));
        let mut session = Self {
            mode: Mode::Pressed,
            start: t,
            last_sample: t,
            max_pointers: pointers.len(),
            first_tap,
            two_finger_tap: true,
            two_finger_focus: None,
            pan: false,
            pinch: false,
            rotate: false,
            pitch: false,
            centroid,
            focus: centroid,
            focus_origin: centroid,
            log_span: 0.0,
            angle: 0.0,
            baseline_span: 0.0,
            angle_origin: 0.0,
            quick: QuickZoomTracker::default(),
            quick_anchor: DVec2::ZERO,
            quick_value: 0.0,
            deltas: Deltas::default(),
            velocity: [VelocityTracker::new(), VelocityTracker::new()],
            zoom_velocity: VelocityTracker::new(),
            rotation_velocity: VelocityTracker::new(),
            quick_velocity: VelocityTracker::new(),
            pointers,
        };
        session.velocity[0].add(t, centroid.x);
        session.velocity[1].add(t, centroid.y);
        if session.pointers.len() >= 2 {
            session.pointer_set_changed(&mut GestureEvents::new());
        }
        session
    }

    fn long_press_deadline(&self, config: &GestureConfig) -> Option<u64> {
        (self.mode == Mode::Pressed && self.first_tap.is_none() && self.pointers.len() == 1)
            .then(|| self.start.saturating_add(nanos(config.long_press_timeout)))
    }

    fn long_press_check(&mut self, now: u64, config: &GestureConfig, out: &mut GestureEvents) {
        if let Some(deadline) = self.long_press_deadline(config)
            && now >= deadline
            && let Some(p) = self.pointers.first()
        {
            out.push(GestureEvent::LongPress { position: p.down });
            self.mode = Mode::Consumed;
            self.two_finger_tap = false;
        }
    }

    fn add_new(&mut self, pointers: &[Pointer]) -> bool {
        let before = self.pointers.len();
        for p in pointers {
            if self.pointers.len() < MAX_POINTERS
                && !self.pointers.iter().any(|q| q.id == p.id)
                && let Some(position) = finite_point(p.position())
            {
                self.pointers.push(Tracked { id: p.id, position, down: position, base: position, travel: 0.0 });
            }
        }
        self.pointers.len() != before
    }

    /// Resets baselines after pointers came or went.
    fn pointer_set_changed(&mut self, out: &mut GestureEvents) {
        self.max_pointers = self.max_pointers.max(self.pointers.len());
        match self.mode {
            Mode::Pressed if self.pointers.len() >= 2 => {
                self.mode = Mode::Transform;
                self.first_tap = None;
            }
            Mode::QuickZoom if self.pointers.len() >= 2 => {
                self.flush(out);
                out.push(GestureEvent::QuickZoomEnd { velocity: 0.0, anchor: self.quick_anchor });
                self.mode = Mode::Transform;
            }
            _ => {}
        }
        self.centroid = mean(self.pointers.iter().map(|p| p.position));
        if self.max_pointers > 2 {
            self.two_finger_tap = false;
        }
        if self.pointers.len() == 2 && self.two_finger_focus.is_none() {
            self.two_finger_focus = Some(self.centroid);
        }
        for p in &mut self.pointers {
            p.base = p.position;
        }
        let positions: SmallVec<[DVec2; 4]> = self.pointers.iter().map(|p| p.position).collect();
        self.baseline_span = span(&positions, self.centroid);
        self.angle_origin = self.angle;
    }

    fn pointer_down(&mut self, event: &TouchEvent<'_>, t: u64, config: &GestureConfig, out: &mut GestureEvents) {
        self.sample(t, event.pointers, true, config, out);
        if self.add_new(event.pointers) {
            self.pointer_set_changed(out);
        }
        self.flush(out);
    }

    fn moved(&mut self, event: &TouchEvent<'_>, t: u64, config: &GestureConfig, out: &mut GestureEvents) {
        // Pointers missing from the event were lost; an event with none of ours is ignored.
        let lost: SmallVec<[u32; 4]> =
            self.pointers.iter().filter(|p| !event.pointers.iter().any(|q| q.id == p.id)).map(|p| p.id).collect();
        if lost.len() == self.pointers.len() {
            return;
        }
        for id in lost {
            self.remove(id, t, out);
        }
        let n = event.pointers.len();
        if n > 0 {
            for (&time, chunk) in event.history.times_ns.iter().zip(event.history.pointers.chunks_exact(n)) {
                let time = time.max(self.last_sample).min(t);
                self.sample(time, chunk, true, config, out);
            }
        }
        self.sample(t, event.pointers, true, config, out);
        if self.add_new(event.pointers) {
            self.pointer_set_changed(out);
        }
        self.flush(out);
    }

    fn pointer_up(&mut self, event: &TouchEvent<'_>, t: u64, config: &GestureConfig, out: &mut GestureEvents) {
        self.sample(t, event.pointers, false, config, out);
        self.flush(out);
        self.remove(event.action_pointer_id, t, out);
    }

    /// The last pointer went up. Returns a tap waiting for a possible second tap.
    fn up(
        &mut self,
        event: &TouchEvent<'_>,
        t: u64,
        config: &GestureConfig,
        out: &mut GestureEvents,
    ) -> Option<PendingTap> {
        self.sample(t, event.pointers, false, config, out);
        self.flush(out);
        match self.mode {
            Mode::Pressed => {
                let down = self.pointers.first()?.down;
                if let Some(first) = self.first_tap {
                    if config.enabled.double_tap_zoom {
                        out.push(GestureEvent::DoubleTap { position: first });
                    } else {
                        out.push(GestureEvent::TapUp { position: down });
                        out.push(GestureEvent::Tap { position: down });
                    }
                    return None;
                }
                out.push(GestureEvent::TapUp { position: down });
                if config.enabled.double_tap_zoom || config.enabled.quick_zoom {
                    return Some(PendingTap { position: down, up_time: t });
                }
                out.push(GestureEvent::Tap { position: down });
            }
            Mode::Transform => {
                self.end_transform(t, config, out);
                if self.two_finger_tap
                    && self.max_pointers == 2
                    && config.enabled.two_finger_tap_zoom
                    && t.saturating_sub(self.start) < nanos(config.two_finger_tap_timeout)
                    && let Some(focus) = self.two_finger_focus
                {
                    out.push(GestureEvent::TwoFingerTap { focus });
                }
            }
            Mode::QuickZoom => {
                let velocity = self.quick_velocity.release_velocity(t);
                out.push(GestureEvent::QuickZoomEnd { velocity, anchor: self.quick_anchor });
            }
            Mode::Consumed => {}
        }
        None
    }

    /// Ends every engaged transform gesture with release velocities.
    fn end_transform(&mut self, t: u64, config: &GestureConfig, out: &mut GestureEvents) {
        if self.pan {
            out.push(GestureEvent::PanEnd { velocity: self.fling_velocity(t, config), focus: self.centroid });
            self.pan = false;
        }
        self.end_multi(t, out);
    }

    /// Ends pinch, rotation and pitch (fewer than two pointers remain).
    fn end_multi(&mut self, t: u64, out: &mut GestureEvents) {
        if self.pinch {
            out.push(GestureEvent::PinchEnd { velocity: self.zoom_velocity.release_velocity(t), focus: self.centroid });
            self.pinch = false;
        }
        if self.rotate {
            let velocity = self.rotation_velocity.release_velocity(t);
            out.push(GestureEvent::RotateEnd { velocity, focus: self.centroid });
            self.rotate = false;
        }
        if self.pitch {
            out.push(GestureEvent::PitchEnd);
            self.pitch = false;
        }
        self.zoom_velocity.clear();
        self.rotation_velocity.clear();
    }

    /// Reports the end of whatever was going on, with zero velocity (no momentum).
    fn cancel(&mut self, out: &mut GestureEvents) {
        self.deltas = Deltas::default();
        if self.pan {
            out.push(GestureEvent::PanEnd { velocity: DVec2::ZERO, focus: self.centroid });
        }
        if self.pinch {
            out.push(GestureEvent::PinchEnd { velocity: 0.0, focus: self.centroid });
        }
        if self.rotate {
            out.push(GestureEvent::RotateEnd { velocity: 0.0, focus: self.centroid });
        }
        if self.pitch {
            out.push(GestureEvent::PitchEnd);
        }
        if self.mode == Mode::QuickZoom {
            out.push(GestureEvent::QuickZoomEnd { velocity: 0.0, anchor: self.quick_anchor });
        }
    }

    fn remove(&mut self, id: u32, t: u64, out: &mut GestureEvents) {
        let before = self.pointers.len();
        self.pointers.retain(|p| p.id != id);
        let after = self.pointers.len();
        if after == before || after == 0 {
            return;
        }
        if before >= 2 && after == 1 {
            self.flush(out);
            self.end_multi(t, out);
        }
        self.pointer_set_changed(out);
    }

    fn fling_velocity(&self, t: u64, config: &GestureConfig) -> DVec2 {
        let v = DVec2::new(self.velocity[0].release_velocity(t), self.velocity[1].release_velocity(t));
        let speed = v.length();
        if !speed.is_finite() || speed <= 0.0 || speed < config.min_fling_velocity {
            DVec2::ZERO
        } else if speed > config.max_fling_velocity {
            v * (config.max_fling_velocity / speed)
        } else {
            v
        }
    }

    /// One sample of pointer positions at time `t`.
    fn sample(
        &mut self,
        t: u64,
        pointers: &[Pointer],
        track_velocity: bool,
        config: &GestureConfig,
        out: &mut GestureEvents,
    ) {
        self.long_press_check(t, config, out);
        self.last_sample = self.last_sample.max(t);
        let mut previous: SmallVec<[DVec2; 4]> = SmallVec::new();
        let mut next: SmallVec<[DVec2; 4]> = SmallVec::new();
        let mut seen: SmallVec<[u32; 4]> = SmallVec::new();
        for p in pointers {
            if seen.contains(&p.id) {
                continue;
            }
            seen.push(p.id);
            let Some(tracked) = self.pointers.iter_mut().find(|q| q.id == p.id) else { continue };
            let Some(position) = finite_point(p.position()) else { continue };
            previous.push(tracked.position);
            next.push(position);
            tracked.position = position;
            tracked.travel = tracked.travel.max(position.distance(tracked.down));
        }
        if previous.is_empty() {
            return;
        }
        let (c0, c1) = (mean(previous.iter().copied()), mean(next.iter().copied()));
        self.focus += c1 - c0;
        self.centroid = mean(self.pointers.iter().map(|p| p.position));

        let (zoom_step, rotate_step) = if previous.len() >= 2 {
            let (s0, s1) = (span(&previous, c0), span(&next, c1));
            if s0 >= MIN_SPAN && s1 >= MIN_SPAN {
                let (mut cross, mut dot) = (0.0, 0.0);
                for (a, b) in previous.iter().zip(&next) {
                    let (a, b) = (*a - c0, *b - c1);
                    cross += a.perp_dot(b);
                    dot += a.dot(b);
                }
                (Some((s1 / s0).log2()), Some(cross.atan2(dot).to_degrees()))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };
        if let Some(z) = zoom_step {
            self.log_span += z;
        }
        if let Some(r) = rotate_step {
            self.angle += r;
        }
        if track_velocity {
            self.velocity[0].add(t, self.focus.x);
            self.velocity[1].add(t, self.focus.y);
            if previous.len() >= 2 {
                self.zoom_velocity.add(t, self.log_span);
                self.rotation_velocity.add(t, self.angle);
            }
        }

        match self.mode {
            Mode::Pressed => self.pressed_moved(t, config, out),
            Mode::Transform => self.transform_moved(c1 - c0, zoom_step, rotate_step, config, out),
            Mode::QuickZoom => {
                if let Some(p) = self.pointers.first() {
                    let dz = self.quick.step(p.position.y, config);
                    self.deltas.quick += dz;
                    self.quick_value += dz;
                    if track_velocity {
                        self.quick_velocity.add(t, self.quick_value);
                    }
                }
            }
            Mode::Consumed => {}
        }
    }

    fn pressed_moved(&mut self, t: u64, config: &GestureConfig, out: &mut GestureEvents) {
        let Some(p) = self.pointers.first().copied() else { return };
        let d = p.position - p.down;
        if self.first_tap.is_some() && config.enabled.quick_zoom && d.y.abs() > config.touch_slop {
            self.first_tap = None;
            self.mode = Mode::QuickZoom;
            self.two_finger_tap = false;
            self.quick = QuickZoomTracker::new(p.down.y, p.position.y);
            self.quick_anchor = p.down;
            self.quick_value = 0.0;
            self.quick_velocity.clear();
            self.quick_velocity.add(t, 0.0);
            out.push(GestureEvent::QuickZoomStart { anchor: p.down });
        } else if d.length() > config.touch_slop {
            self.first_tap = None;
            self.mode = Mode::Transform;
            self.two_finger_tap = false;
            if config.enabled.pan {
                self.pan = true;
                out.push(GestureEvent::PanStart { focus: self.centroid });
                // The whole distance since touch-down: the grabbed point stays under the finger.
                self.deltas.pan += self.focus - self.focus_origin;
            }
        }
    }

    fn transform_moved(
        &mut self,
        step: DVec2,
        zoom_step: Option<f64>,
        rotate_step: Option<f64>,
        config: &GestureConfig,
        out: &mut GestureEvents,
    ) {
        let focus = self.centroid;
        if self.pointers.len() >= 2 {
            if self.pitch {
                self.deltas.pitch -= step.y * PITCH_DEGREES_PER_PX;
                return;
            }
            if config.enabled.pitch
                && self.pointers.len() == 2
                && !self.pinch
                && !self.rotate
                && !self.pan
                && self.pitch_detected(config)
            {
                self.pitch = true;
                self.two_finger_tap = false;
                out.push(GestureEvent::PitchStart { focus });
                return;
            }
            if self.pinch {
                if let Some(z) = zoom_step {
                    self.deltas.zoom += z;
                }
            } else if config.enabled.zoom {
                let positions: SmallVec<[DVec2; 4]> = self.pointers.iter().map(|p| p.position).collect();
                let current = span(&positions, focus);
                if self.baseline_span >= MIN_SPAN
                    && current >= MIN_SPAN
                    && (current - self.baseline_span).abs() > config.zoom_start_span
                {
                    self.pinch = true;
                    out.push(GestureEvent::PinchStart { focus });
                    // The whole change since the baseline: the fingers keep their ground points.
                    self.deltas.zoom += (current / self.baseline_span).log2();
                }
            }
            if self.rotate {
                if let Some(r) = rotate_step {
                    self.deltas.rotate += r;
                }
            } else if config.enabled.rotate && (self.angle - self.angle_origin).abs() > config.rotation_threshold_deg {
                // The threshold itself is not applied, so rotation starts without a jump.
                self.rotate = true;
                out.push(GestureEvent::RotateStart { focus });
            }
        }
        if self.pan {
            self.deltas.pan += step;
        } else if config.enabled.pan
            && ((self.focus - self.focus_origin).length() > config.touch_slop || self.pinch || self.rotate)
        {
            self.pan = true;
            out.push(GestureEvent::PanStart { focus });
            self.deltas.pan += self.focus - self.focus_origin;
        }
        if self.pan || self.pinch || self.rotate || self.pointers.iter().any(|p| p.travel > config.two_finger_tap_slop)
        {
            self.two_finger_tap = false;
        }
    }

    /// Two fingers side by side, both moving vertically the same way past the slop.
    fn pitch_detected(&self, config: &GestureConfig) -> bool {
        let [a, b] = [self.pointers[0], self.pointers[1]];
        let (da, db) = (a.position - a.base, b.position - b.base);
        let vertical = |d: DVec2| d.y.abs() > config.touch_slop && d.y.abs() > 2.0 * d.x.abs();
        vertical(da)
            && vertical(db)
            && da.y.signum() == db.y.signum()
            && (a.position.y - b.position.y).abs() < (a.position.x - b.position.x).abs()
    }

    /// Reports the continuous changes accumulated so far.
    fn flush(&mut self, out: &mut GestureEvents) {
        let d = std::mem::take(&mut self.deltas);
        let focus = self.centroid;
        if d.pan != DVec2::ZERO {
            out.push(GestureEvent::Pan { delta: d.pan, focus });
        }
        if d.zoom != 0.0 {
            out.push(GestureEvent::Pinch { zoom_delta: d.zoom, focus });
        }
        if d.rotate != 0.0 {
            out.push(GestureEvent::Rotate { delta_deg: d.rotate, focus });
        }
        if d.pitch != 0.0 {
            out.push(GestureEvent::Pitch { delta_deg: d.pitch, focus });
        }
        if d.quick != 0.0 {
            out.push(GestureEvent::QuickZoom { zoom_delta: d.quick, anchor: self.quick_anchor });
        }
    }
}
