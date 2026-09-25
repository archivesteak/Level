//! The camera controller: one map's camera, constraints, animations, momentum and gestures.

use std::time::Duration;

use glam::DVec2;

use crate::animation::{CameraAnimation, DEFAULT_EASE_DURATION, EaseOptions, FlyOptions};
use crate::camera::{Camera, CameraConstraints, EdgeInsets, Viewport};
use crate::coords::{LngLat, LngLatBounds};
use crate::easing::{Easing, Spring};
use crate::fit::{fit_bounds, fit_points};
use crate::gesture::{
    GestureConfig, GestureEvent, GesturePhase, GestureRecognizer, PITCH_DEGREES_PER_PX, PlatformGesture,
    QuickZoomTracker, TouchEvent, TouchKind, ZoomLimitBehavior,
};
use crate::math::finite_point;
use crate::momentum::{Decay, Fling};
use crate::transform::Transform;

/// Zoom momentum below this many levels per second is not worth animating.
const MIN_ZOOM_FLING_VELOCITY: f64 = 0.1;

/// At most this many undrained events are kept; older ones are dropped.
const MAX_QUEUED_EVENTS: usize = 256;

/// Why the camera changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangeReason {
    /// The user: a gesture, its momentum, or an animation a gesture started (double-tap zoom, snap to north, zoom
    /// spring-back).
    Gesture,
    /// An animated change the app requested (`ease_to`, `fly_to`, animated `fit`).
    Animation,
    /// An immediate change the app requested (`jump_to`, new constraints).
    Api,
}

/// Something the host should know about, drained with [`CameraController::drain_events`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ControllerEvent {
    /// The camera changed. Consecutive changes with the same reason are coalesced.
    CameraChanged(ChangeReason),
    /// Everything settled after a change: no pointer down, no animation, no momentum. Emitted once per settle.
    Idle,
    /// A tap ended; it may still become a double tap. Use it to hit-test features that should respond at once.
    TapUp {
        /// Where, in logical px.
        position: DVec2,
    },
    /// A confirmed single tap (after the double-tap timeout): a click on the map.
    Tap {
        /// Where, in logical px.
        position: DVec2,
    },
    /// A long press.
    LongPress {
        /// Where, in logical px.
        position: DVec2,
    },
}

/// How a camera change reaches its target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Transition {
    /// Immediately.
    Jump,
    /// Eased.
    Ease(EaseOptions),
    /// Along a van Wijk–Nuij flight.
    Fly(FlyOptions),
}

#[derive(Clone, Debug)]
struct RunningAnimation {
    animation: CameraAnimation,
    /// Set by the first tick, so the first frame shows the start camera.
    start: Option<u64>,
    reason: ChangeReason,
}

#[derive(Clone, Copy, Debug)]
struct PanMomentum {
    fling: Fling,
    focus: DVec2,
    start: u64,
    applied: DVec2,
}

#[derive(Clone, Copy, Debug)]
struct ZoomMomentum {
    decay: Decay,
    anchor: DVec2,
    start: u64,
    applied: f64,
}

/// A one-property animation applied as deltas, so it composes with momentum and ongoing gestures (snap to north,
/// zoom spring-back).
#[derive(Clone, Copy, Debug)]
struct Adjust {
    from: f64,
    to: f64,
    anchor: DVec2,
    easing: Easing,
    duration: Duration,
    start: Option<u64>,
    applied: f64,
}

impl Adjust {
    /// Advances to `now`: the change to apply since the last step, and whether it is done.
    fn step(&mut self, now: u64) -> (f64, bool) {
        let start = *self.start.get_or_insert(now);
        let elapsed = Duration::from_nanos(now.saturating_sub(start));
        let done = elapsed >= self.duration;
        let value = if done {
            self.to
        } else {
            let e = self.easing.ease(elapsed.as_secs_f64() / self.duration.as_secs_f64());
            self.from + (self.to - self.from) * e
        };
        let delta = value - self.applied;
        self.applied = value;
        (delta, done)
    }
}

/// Cumulative values last seen from each platform recogniser, while it is active.
#[derive(Clone, Copy, Debug, Default)]
struct PlatformState {
    pan: Option<DVec2>,
    pinch: Option<f64>,
    rotate: Option<f64>,
    pitch: Option<f64>,
    quick: Option<(QuickZoomTracker, DVec2)>,
}

impl PlatformState {
    fn is_active(&self) -> bool {
        self.pan.is_some()
            || self.pinch.is_some()
            || self.rotate.is_some()
            || self.pitch.is_some()
            || self.quick.is_some()
    }
}

/// One map's camera and everything that moves it: constraints, API animations, gestures (raw touches or platform
/// recognisers) and momentum.
///
/// Drive it with [`handle_touch`](Self::handle_touch) or [`handle_platform_gesture`](Self::handle_platform_gesture)
/// for input, call [`tick`](Self::tick) with the frame's target present time while it returns `true`, and when
/// [`next_deadline`](Self::next_deadline) passes (pending tap / long press), and read
/// [`drain_events`](Self::drain_events). Every timestamp is nanoseconds on one monotonic clock. The camera is
/// always finite and constrained, whatever the input.
///
/// ```
/// use level_geo::{Camera, CameraController, EaseOptions, LngLat, Viewport};
///
/// let mut map = CameraController::new(Camera::new(LngLat::new(-122.68, 45.52), 12.0), Viewport::new(412.0, 915.0, 2.625));
/// map.ease_to(Camera::new(LngLat::new(-122.6, 45.5), 14.0), EaseOptions::default());
/// let mut now = 0;
/// while map.tick(now) {
///     now += 8_333_333; // 120 Hz
/// }
/// assert_eq!(map.camera().zoom, 14.0);
/// ```
#[derive(Clone, Debug)]
pub struct CameraController {
    transform: Transform,
    constraints: CameraConstraints,
    recognizer: GestureRecognizer,
    animation: Option<RunningAnimation>,
    pan_momentum: Option<PanMomentum>,
    zoom_momentum: Option<ZoomMomentum>,
    zoom_adjust: Option<Adjust>,
    bearing_adjust: Option<Adjust>,
    /// Zoom before rubber-banding, while a zoom gesture is active.
    raw_zoom: Option<f64>,
    platform: PlatformState,
    events: Vec<ControllerEvent>,
    idle_pending: bool,
}

impl CameraController {
    /// A controller with default constraints and the default (Android) gesture configuration.
    #[must_use]
    pub fn new(camera: Camera, viewport: Viewport) -> Self {
        Self::with_options(camera, viewport, CameraConstraints::default(), GestureConfig::default())
    }

    /// A controller with explicit constraints and gesture configuration.
    #[must_use]
    pub fn with_options(
        camera: Camera,
        viewport: Viewport,
        constraints: CameraConstraints,
        config: GestureConfig,
    ) -> Self {
        let constraints = constraints.sanitized();
        Self {
            transform: Transform::new(constraints.constrain(camera), viewport),
            constraints,
            recognizer: GestureRecognizer::new(config),
            animation: None,
            pan_momentum: None,
            zoom_momentum: None,
            zoom_adjust: None,
            bearing_adjust: None,
            raw_zoom: None,
            platform: PlatformState::default(),
            events: Vec::new(),
            idle_pending: false,
        }
    }

    /// The current camera.
    #[must_use]
    pub fn camera(&self) -> &Camera {
        self.transform.camera()
    }

    /// The current transform, for projection and GPU matrices.
    #[must_use]
    pub fn transform(&self) -> &Transform {
        &self.transform
    }

    /// The viewport.
    #[must_use]
    pub fn viewport(&self) -> &Viewport {
        self.transform.viewport()
    }

    /// Resizes the viewport. The camera keeps its centre, zoom, bearing and pitch.
    pub fn set_viewport(&mut self, viewport: Viewport) {
        self.transform.set_viewport(viewport);
    }

    /// The constraints.
    #[must_use]
    pub fn constraints(&self) -> &CameraConstraints {
        &self.constraints
    }

    /// Replaces the constraints (sanitised) and applies them to the camera at once.
    pub fn set_constraints(&mut self, constraints: CameraConstraints) {
        self.constraints = constraints.sanitized();
        let camera = *self.camera();
        self.apply(camera, ChangeReason::Api, false);
        self.maybe_idle();
    }

    /// The gesture configuration.
    #[must_use]
    pub fn gesture_config(&self) -> &GestureConfig {
        self.recognizer.config()
    }

    /// Replaces the gesture configuration (sanitised).
    pub fn set_gesture_config(&mut self, config: GestureConfig) {
        self.recognizer.set_config(config);
    }

    /// Queued events since the last drain, oldest first.
    pub fn drain_events(&mut self) -> std::vec::Drain<'_, ControllerEvent> {
        self.events.drain(..)
    }

    /// Whether an animation, momentum or spring is running (the host should keep ticking).
    #[must_use]
    pub fn is_animating(&self) -> bool {
        self.animation.is_some()
            || self.pan_momentum.is_some()
            || self.zoom_momentum.is_some()
            || self.zoom_adjust.is_some()
            || self.bearing_adjust.is_some()
    }

    /// Whether a gesture is in progress (a pointer is down or a platform recogniser is active).
    #[must_use]
    pub fn is_gesture_active(&self) -> bool {
        self.recognizer.is_active() || self.platform.is_active()
    }

    /// When [`tick`](Self::tick) must next run even if nothing animates: a pending tap confirmation or long press.
    #[must_use]
    pub fn next_deadline(&self) -> Option<u64> {
        self.recognizer.next_deadline()
    }

    /// Where the camera will come to rest if nothing else happens: an animation's target, or the camera with the
    /// remaining momentum and springs applied. Use it to prefetch tiles where a fling will end.
    #[must_use]
    pub fn predicted_camera(&self) -> Camera {
        if let Some(running) = &self.animation {
            return self.constraints.constrain(*running.animation.to());
        }
        let mut t = self.transform.clone();
        if let Some(m) = &self.pan_momentum {
            let remaining = m.fling.final_offset() - m.applied;
            if let Some(camera) = panned(&t, m.focus - remaining, m.focus) {
                t.set_camera(self.constraints.constrain(camera));
            }
        }
        if let Some(m) = &self.zoom_momentum {
            let zoom = t.camera().zoom + m.decay.final_offset() - m.applied;
            t.set_camera(turned(&t, &self.constraints, zoom, t.camera().bearing, m.anchor, false));
        }
        if let Some(a) = &self.zoom_adjust {
            t.set_camera(turned(&t, &self.constraints, a.to, t.camera().bearing, a.anchor, false));
        }
        if let Some(a) = &self.bearing_adjust {
            t.set_camera(turned(&t, &self.constraints, t.camera().zoom, a.to, a.anchor, false));
        }
        *t.camera()
    }

    /// Moves the camera at once (constrained). Stops animations and momentum.
    pub fn jump_to(&mut self, camera: Camera) {
        self.cancel_transitions();
        self.raw_zoom = None;
        self.apply(camera, ChangeReason::Api, false);
        self.maybe_idle();
    }

    /// Eases to `camera` (constrained). Stops other animations and momentum. With
    /// [`around`](EaseOptions::around) the target's centre is ignored and the ground point under that screen point
    /// stays put.
    pub fn ease_to(&mut self, camera: Camera, options: EaseOptions) {
        self.start_ease(camera, options, ChangeReason::Animation);
    }

    /// Flies to `camera` (constrained) along the van Wijk–Nuij path. Stops other animations and momentum.
    pub fn fly_to(&mut self, camera: Camera, options: FlyOptions) {
        let from = *self.camera();
        let to = self.constraints.constrain(camera);
        let easing = options.easing.unwrap_or(Easing::STANDARD);
        let animation = CameraAnimation::fly(from, to, self.viewport(), options.duration, easing);
        self.start_animation(animation, ChangeReason::Animation);
    }

    /// Moves to `camera` by the given transition.
    pub fn transition_to(&mut self, camera: Camera, transition: Transition) {
        match transition {
            Transition::Jump => self.jump_to(camera),
            Transition::Ease(options) => self.ease_to(camera, options),
            Transition::Fly(options) => self.fly_to(camera, options),
        }
    }

    /// Fits `bounds` inside the viewport minus the camera's padding and `padding`, keeping the current bearing and
    /// padding, unpitched, and at most the maximum zoom (see [`fit_bounds`]).
    pub fn fit(&mut self, bounds: &LngLatBounds, padding: EdgeInsets, transition: Transition) {
        let camera = *self.camera();
        let viewport = *self.viewport();
        let fitted = fit_bounds(
            bounds,
            &viewport,
            camera.padding + padding.sanitized(),
            camera.bearing,
            self.constraints.max_zoom,
        );
        self.transition_to(fitted.with_padding_preserving_view(camera.padding, &viewport), transition);
    }

    /// Like [`fit`](Self::fit) for points (see [`fit_points`]). Returns `false`, and does nothing, if no point is
    /// finite.
    pub fn fit_points(&mut self, points: &[LngLat], padding: EdgeInsets, transition: Transition) -> bool {
        let camera = *self.camera();
        let viewport = *self.viewport();
        let total = camera.padding + padding.sanitized();
        let Some(fitted) = fit_points(points, &viewport, total, camera.bearing, self.constraints.max_zoom) else {
            return false;
        };
        self.transition_to(fitted.with_padding_preserving_view(camera.padding, &viewport), transition);
        true
    }

    /// Zooms by `delta` levels around `anchor` (logical px) for a mouse wheel or trackpad, keeping the ground point
    /// under `anchor` in place. Stops other animations and momentum. `animated` suits wheel notches: a notch while
    /// the previous one is still easing extends its target, so quick scrolling accumulates smoothly. Otherwise
    /// (trackpads, high-resolution wheels) the change is immediate. Ignored when zoom gestures are off.
    pub fn scroll_zoom(&mut self, delta: f64, anchor: DVec2, animated: bool) {
        let Some(anchor) = finite_point(anchor) else { return };
        if !delta.is_finite() || !self.gesture_config().enabled.zoom {
            return;
        }
        self.raw_zoom = None;
        let camera = *self.camera();
        if animated {
            let base = match &self.animation {
                Some(running) if running.reason == ChangeReason::Gesture => running.animation.to().zoom,
                _ => camera.zoom,
            };
            let zoom = self.constraints.clamp_zoom(base + delta);
            if (zoom - base).abs() < 1e-9 {
                return; // At a limit: nothing to add.
            }
            let options = EaseOptions { around: Some(anchor), ..EaseOptions::default() };
            self.start_ease(Camera { zoom, ..camera }, options, ChangeReason::Gesture);
        } else {
            self.cancel_transitions();
            let camera = turned(&self.transform, &self.constraints, camera.zoom + delta, camera.bearing, anchor, false);
            self.apply(camera, ChangeReason::Gesture, false);
            self.maybe_idle();
        }
    }

    /// Stops every animation, momentum and spring where it is.
    pub fn cancel_transitions(&mut self) {
        self.animation = None;
        self.pan_momentum = None;
        self.zoom_momentum = None;
        self.zoom_adjust = None;
        self.bearing_adjust = None;
    }

    /// Processes a raw touch event (Android, desktop). A new pointer stops animations and momentum at once.
    pub fn handle_touch(&mut self, event: &TouchEvent<'_>) {
        if matches!(event.kind, TouchKind::Down | TouchKind::PointerDown) {
            self.cancel_transitions();
        }
        for gesture in self.recognizer.handle(event) {
            self.apply_gesture(gesture, event.time_ns);
        }
        self.after_input();
    }

    /// Processes a callback from a platform gesture recogniser (iOS).
    pub fn handle_platform_gesture(&mut self, gesture: &PlatformGesture, time_ns: u64) {
        let config = *self.gesture_config();
        match *gesture {
            PlatformGesture::TouchDown { .. } => self.cancel_transitions(),
            PlatformGesture::Pan { phase, location, translation, velocity } => {
                if !config.enabled.pan {
                    return;
                }
                if phase == GesturePhase::Began {
                    self.cancel_transitions();
                    self.platform.pan = Some(DVec2::ZERO);
                }
                let last = self.platform.pan.unwrap_or(DVec2::ZERO);
                if let (Some(location), Some(translation)) = (finite_point(location), finite_point(translation)) {
                    self.platform.pan = Some(translation);
                    let delta = translation - last;
                    if delta != DVec2::ZERO
                        && let Some(camera) = panned(&self.transform, location - delta, location)
                    {
                        self.apply(camera, ChangeReason::Gesture, self.rubber_band());
                    }
                }
                if phase.is_final() {
                    self.platform.pan = None;
                    if phase == GesturePhase::Ended
                        && let (Some(location), Some(velocity)) = (finite_point(location), finite_point(velocity))
                    {
                        let speed = velocity.length();
                        if speed >= config.min_fling_velocity && speed > 0.0 {
                            let velocity = velocity * (speed.min(config.max_fling_velocity) / speed);
                            self.start_fling(velocity, location, time_ns);
                        }
                    }
                }
            }
            PlatformGesture::Pinch { phase, location, scale, velocity } => {
                if !config.enabled.zoom {
                    return;
                }
                if phase == GesturePhase::Began {
                    self.cancel_transitions();
                    self.platform.pinch = Some(1.0);
                    self.raw_zoom = None;
                }
                let last = self.platform.pinch.unwrap_or(1.0);
                let location = finite_point(location).unwrap_or_else(|| self.transform.focal_point());
                if scale.is_finite() && scale > 0.0 {
                    self.platform.pinch = Some(scale);
                    let dz = (scale / last).log2();
                    if dz.is_finite() && dz != 0.0 {
                        self.gesture_zoom(dz, location);
                    }
                }
                if phase.is_final() {
                    let scale = self.platform.pinch.take().unwrap_or(1.0);
                    let v =
                        if phase == GesturePhase::Ended { velocity / (scale * std::f64::consts::LN_2) } else { 0.0 };
                    self.end_zoom_gesture(Some(v), location, time_ns);
                }
            }
            PlatformGesture::Rotate { phase, location, rotation, .. } => {
                if !config.enabled.rotate {
                    return;
                }
                if phase == GesturePhase::Began {
                    self.cancel_transitions();
                    self.platform.rotate = Some(0.0);
                }
                let last = self.platform.rotate.unwrap_or(0.0);
                let location = finite_point(location).unwrap_or_else(|| self.transform.focal_point());
                if rotation.is_finite() {
                    self.platform.rotate = Some(rotation);
                    let delta = (rotation - last).to_degrees();
                    if delta != 0.0 {
                        self.rotate_by(delta, location);
                    }
                }
                if phase.is_final() {
                    self.platform.rotate = None;
                    self.snap_to_north();
                }
            }
            PlatformGesture::Pitch { phase, translation } => {
                if !config.enabled.pitch {
                    return;
                }
                if phase == GesturePhase::Began {
                    self.cancel_transitions();
                    self.platform.pitch = Some(0.0);
                }
                let last = self.platform.pitch.unwrap_or(0.0);
                if translation.is_finite() {
                    self.platform.pitch = Some(translation);
                    self.pitch_by(-(translation - last) * PITCH_DEGREES_PER_PX);
                }
                if phase.is_final() {
                    self.platform.pitch = None;
                }
            }
            PlatformGesture::OneFingerZoom { phase, location } => {
                if !config.enabled.quick_zoom {
                    return;
                }
                let Some(location) = finite_point(location) else {
                    if phase.is_final()
                        && let Some((_, anchor)) = self.platform.quick.take()
                    {
                        self.end_zoom_gesture(None, anchor, time_ns);
                    }
                    return;
                };
                if phase == GesturePhase::Began || self.platform.quick.is_none() {
                    self.cancel_transitions();
                    self.raw_zoom = None;
                    self.platform.quick = Some((QuickZoomTracker::new(location.y, location.y), location));
                }
                if let Some((mut tracker, anchor)) = self.platform.quick {
                    let dz = tracker.step(location.y, &config);
                    self.platform.quick = Some((tracker, anchor));
                    if dz != 0.0 {
                        self.gesture_zoom(dz, anchor);
                    }
                    if phase.is_final() {
                        self.platform.quick = None;
                        self.end_zoom_gesture(None, anchor, time_ns);
                    }
                }
            }
            PlatformGesture::Tap { location, taps, touches } => {
                let Some(position) = finite_point(location) else { return };
                match (taps, touches) {
                    (1, 1) => {
                        self.push(ControllerEvent::TapUp { position });
                        self.push(ControllerEvent::Tap { position });
                    }
                    (2, 1) if config.enabled.double_tap_zoom => self.zoom_by_animated(1.0, position),
                    (1, 2) if config.enabled.two_finger_tap_zoom => self.zoom_by_animated(-1.0, position),
                    _ => {}
                }
            }
            PlatformGesture::LongPress { phase, location } => {
                if phase == GesturePhase::Began
                    && let Some(position) = finite_point(location)
                {
                    self.push(ControllerEvent::LongPress { position });
                }
            }
        }
        self.after_input();
    }

    /// Advances animations, momentum and timers to `now_ns` (the frame's target present time). Returns whether
    /// anything is still moving, i.e. whether another frame is needed.
    pub fn tick(&mut self, now_ns: u64) -> bool {
        for gesture in self.recognizer.poll(now_ns) {
            self.apply_gesture(gesture, now_ns);
        }
        let rubber = self.rubber_band();

        if let Some(running) = &mut self.animation {
            let start = *running.start.get_or_insert(now_ns);
            let (camera, done) = running.animation.sample(Duration::from_nanos(now_ns.saturating_sub(start)));
            let reason = running.reason;
            if done {
                self.animation = None;
            }
            self.apply(camera, reason, false);
        }

        if let Some(m) = &mut self.pan_momentum {
            let elapsed = Duration::from_nanos(now_ns.saturating_sub(m.start));
            let offset = m.fling.offset_at(elapsed);
            let (delta, focus) = (offset - m.applied, m.focus);
            m.applied = offset;
            if elapsed >= m.fling.duration() {
                self.pan_momentum = None;
            }
            if delta != DVec2::ZERO {
                match panned(&self.transform, focus - delta, focus) {
                    Some(camera) => self.apply(camera, ChangeReason::Gesture, rubber),
                    None => self.pan_momentum = None,
                }
            }
        }

        if let Some(m) = &mut self.zoom_momentum {
            let elapsed = Duration::from_nanos(now_ns.saturating_sub(m.start));
            let offset = m.decay.offset_at(elapsed);
            let (delta, anchor) = (offset - m.applied, m.anchor);
            m.applied = offset;
            if elapsed >= m.decay.duration() {
                self.zoom_momentum = None;
            }
            if delta != 0.0 {
                let camera = *self.camera();
                let camera =
                    turned(&self.transform, &self.constraints, camera.zoom + delta, camera.bearing, anchor, false);
                self.apply(camera, ChangeReason::Gesture, false);
            }
        }

        if let Some(adjust) = &mut self.zoom_adjust {
            let (delta, done) = adjust.step(now_ns);
            let (to, anchor) = (adjust.to, adjust.anchor);
            if done {
                self.zoom_adjust = None;
            }
            let camera = *self.camera();
            let zoom = if done && (camera.zoom + delta - to).abs() < 1e-6 { to } else { camera.zoom + delta };
            let camera = turned(&self.transform, &self.constraints, zoom, camera.bearing, anchor, true);
            self.apply(camera, ChangeReason::Gesture, true);
        }

        if let Some(adjust) = &mut self.bearing_adjust {
            let (delta, done) = adjust.step(now_ns);
            let (to, anchor) = (adjust.to, adjust.anchor);
            if done {
                self.bearing_adjust = None;
            }
            let camera = *self.camera();
            let bearing = camera.bearing + delta;
            let bearing =
                if done && crate::math::shortest_angle_delta(bearing, to).abs() < 1e-6 { to } else { bearing };
            let camera = turned(&self.transform, &self.constraints, camera.zoom, bearing, anchor, rubber);
            self.apply(camera, ChangeReason::Gesture, rubber);
        }

        self.after_input();
        self.is_animating()
    }

    // --- internals ---------------------------------------------------------------------------------------------

    fn rubber_band(&self) -> bool {
        self.gesture_config().zoom_limits == ZoomLimitBehavior::RubberBand
    }

    fn push(&mut self, event: ControllerEvent) {
        if let ControllerEvent::CameraChanged(_) = event
            && self.events.last() == Some(&event)
        {
            return;
        }
        if self.events.len() >= MAX_QUEUED_EVENTS {
            self.events.remove(0);
        }
        self.events.push(event);
    }

    /// Constrains and sets the camera; records the change.
    fn apply(&mut self, camera: Camera, reason: ChangeReason, allow_zoom_overshoot: bool) {
        let camera = self.constraints.constrain_with_zoom_overshoot(camera, allow_zoom_overshoot);
        if camera != *self.transform.camera() {
            self.transform.set_camera(camera);
            self.idle_pending = true;
            self.push(ControllerEvent::CameraChanged(reason));
        }
    }

    fn start_ease(&mut self, camera: Camera, options: EaseOptions, reason: ChangeReason) {
        let from = *self.camera();
        let to = self.constraints.constrain(camera);
        let easing = options.easing.unwrap_or(self.gesture_config().easing);
        let duration = options.duration.or_else(|| easing.natural_duration()).unwrap_or(DEFAULT_EASE_DURATION);
        let animation = match options.around.and_then(finite_point) {
            Some(around) => CameraAnimation::ease_around(from, to, around, self.viewport(), duration, easing),
            None => CameraAnimation::ease(from, to, duration, easing),
        };
        self.start_animation(animation, reason);
    }

    fn start_animation(&mut self, animation: CameraAnimation, reason: ChangeReason) {
        self.cancel_transitions();
        if animation.duration().is_zero() {
            self.apply(*animation.to(), reason, false);
        } else {
            self.animation = Some(RunningAnimation { animation, start: None, reason });
        }
        self.maybe_idle();
    }

    fn start_fling(&mut self, velocity: DVec2, focus: DVec2, time: u64) {
        let fling = Fling::new(self.gesture_config().fling, velocity, self.viewport().pixel_ratio);
        if !fling.duration().is_zero() {
            self.pan_momentum = Some(PanMomentum { fling, focus, start: time, applied: DVec2::ZERO });
        }
    }

    fn zoom_by_animated(&mut self, delta: f64, anchor: DVec2) {
        let camera = *self.camera();
        let zoom = self.constraints.clamp_zoom(camera.zoom + delta);
        if (zoom - camera.zoom).abs() < 1e-9 {
            return;
        }
        let options = EaseOptions { around: Some(anchor), ..EaseOptions::default() };
        self.start_ease(Camera { zoom, ..camera }, options, ChangeReason::Gesture);
    }

    /// The zoom a rubber-banded zoom corresponds to before resistance.
    fn unrubber(&self, zoom: f64) -> f64 {
        let c = &self.constraints;
        let inverse = |shown: f64| {
            let shown = shown.clamp(0.0, 0.999);
            (1.0 / (1.0 - shown) - 1.0) / 0.55
        };
        if zoom > c.max_zoom {
            c.max_zoom + inverse(zoom - c.max_zoom)
        } else if zoom < c.min_zoom {
            c.min_zoom - inverse(c.min_zoom - zoom)
        } else {
            zoom
        }
    }

    fn gesture_zoom(&mut self, delta: f64, focus: DVec2) {
        let c = self.constraints;
        let raw = self.raw_zoom.unwrap_or_else(|| self.unrubber(self.camera().zoom)) + delta;
        let (raw, zoom) = match self.gesture_config().zoom_limits {
            ZoomLimitBehavior::Clamp => {
                let z = raw.clamp(c.min_zoom, c.max_zoom);
                (z, z)
            }
            ZoomLimitBehavior::RubberBand => {
                let raw = raw.clamp(c.min_zoom - 100.0, c.max_zoom + 100.0);
                (raw, rubber_band(raw, c.min_zoom, c.max_zoom))
            }
        };
        self.raw_zoom = Some(raw);
        let rubber = self.rubber_band();
        let camera = turned(&self.transform, &self.constraints, zoom, self.camera().bearing, focus, rubber);
        self.apply(camera, ChangeReason::Gesture, rubber);
    }

    fn end_zoom_gesture(&mut self, velocity: Option<f64>, focus: DVec2, time: u64) {
        self.raw_zoom = None;
        if !self.spring_back(focus)
            && let Some(v) = velocity
            && v.is_finite()
            && v.abs() >= MIN_ZOOM_FLING_VELOCITY
        {
            self.zoom_momentum = Some(ZoomMomentum { decay: Decay::zoom(v), anchor: focus, start: time, applied: 0.0 });
        }
    }

    /// Starts springing the zoom back inside the limits, if it is outside. Returns whether it did.
    fn spring_back(&mut self, anchor: DVec2) -> bool {
        let zoom = self.camera().zoom;
        let target = self.constraints.clamp_zoom(zoom);
        if (zoom - target).abs() < 1e-9 {
            return false;
        }
        let spring = Spring::DEFAULT;
        self.zoom_adjust = Some(Adjust {
            from: zoom,
            to: target,
            anchor,
            easing: Easing::Spring(spring),
            duration: spring.settling_duration(),
            start: None,
            applied: zoom,
        });
        true
    }

    fn rotate_by(&mut self, delta_deg: f64, focus: DVec2) {
        let camera = *self.camera();
        let rubber = self.rubber_band();
        let camera = turned(&self.transform, &self.constraints, camera.zoom, camera.bearing - delta_deg, focus, rubber);
        self.apply(camera, ChangeReason::Gesture, rubber);
    }

    fn pitch_by(&mut self, delta_deg: f64) {
        let camera = *self.camera();
        let rubber = self.rubber_band();
        self.apply(Camera { pitch: camera.pitch + delta_deg, ..camera }, ChangeReason::Gesture, rubber);
    }

    fn snap_to_north(&mut self) {
        let bearing = self.camera().bearing;
        if bearing == 0.0 || bearing.abs() >= self.gesture_config().snap_to_north_deg {
            return;
        }
        let easing = self.gesture_config().easing;
        self.bearing_adjust = Some(Adjust {
            from: bearing,
            to: 0.0,
            anchor: self.transform.focal_point(),
            easing,
            duration: easing.natural_duration().unwrap_or(DEFAULT_EASE_DURATION),
            start: None,
            applied: bearing,
        });
    }

    fn apply_gesture(&mut self, gesture: GestureEvent, time: u64) {
        match gesture {
            GestureEvent::PanStart { .. }
            | GestureEvent::RotateStart { .. }
            | GestureEvent::PitchStart { .. }
            | GestureEvent::PitchEnd => {}
            GestureEvent::Pan { delta, focus } => {
                if let Some(camera) = panned(&self.transform, focus - delta, focus) {
                    self.apply(camera, ChangeReason::Gesture, self.rubber_band());
                }
            }
            GestureEvent::PanEnd { velocity, focus } => {
                if velocity != DVec2::ZERO {
                    self.start_fling(velocity, focus, time);
                }
            }
            GestureEvent::PinchStart { .. } | GestureEvent::QuickZoomStart { .. } => {
                self.raw_zoom = Some(self.unrubber(self.camera().zoom));
            }
            GestureEvent::Pinch { zoom_delta, focus } | GestureEvent::QuickZoom { zoom_delta, anchor: focus } => {
                self.gesture_zoom(zoom_delta, focus);
            }
            GestureEvent::PinchEnd { velocity, focus } => self.end_zoom_gesture(Some(velocity), focus, time),
            GestureEvent::QuickZoomEnd { anchor, .. } => self.end_zoom_gesture(None, anchor, time),
            GestureEvent::Rotate { delta_deg, focus } => self.rotate_by(delta_deg, focus),
            GestureEvent::RotateEnd { .. } => self.snap_to_north(),
            GestureEvent::Pitch { delta_deg, .. } => self.pitch_by(delta_deg),
            GestureEvent::TapUp { position } => self.push(ControllerEvent::TapUp { position }),
            GestureEvent::Tap { position } => self.push(ControllerEvent::Tap { position }),
            GestureEvent::LongPress { position } => self.push(ControllerEvent::LongPress { position }),
            GestureEvent::DoubleTap { position } => {
                if self.gesture_config().enabled.double_tap_zoom {
                    self.zoom_by_animated(1.0, position);
                }
            }
            GestureEvent::TwoFingerTap { focus } => {
                if self.gesture_config().enabled.two_finger_tap_zoom {
                    self.zoom_by_animated(-1.0, focus);
                }
            }
        }
    }

    /// After any input: once no gesture is active, make sure the zoom returns inside its limits, then report
    /// idleness.
    fn after_input(&mut self) {
        if !self.is_gesture_active() {
            self.raw_zoom = None;
            if self.zoom_adjust.is_none() && self.animation.is_none() {
                self.spring_back(self.transform.focal_point());
            }
        }
        self.maybe_idle();
    }

    fn maybe_idle(&mut self) {
        if self.idle_pending && !self.is_animating() && !self.is_gesture_active() {
            self.idle_pending = false;
            self.push(ControllerEvent::Idle);
        }
    }
}

/// The camera that moves the ground point under `from` to `to` (same zoom, bearing and pitch).
fn panned(t: &Transform, from: DVec2, to: DVec2) -> Option<Camera> {
    let ground = t.screen_to_mercator(from)?;
    let center = t.center_for(ground, to)?;
    Some(Camera { center: center.to_lng_lat(), ..*t.camera() })
}

/// The camera with a new zoom and bearing that keeps the ground point under `anchor` there. The zoom is
/// constrained first, so the anchor holds even at a limit.
fn turned(
    t: &Transform,
    constraints: &CameraConstraints,
    zoom: f64,
    bearing: f64,
    anchor: DVec2,
    allow_zoom_overshoot: bool,
) -> Camera {
    let camera =
        constraints.constrain_with_zoom_overshoot(Camera { zoom, bearing, ..*t.camera() }, allow_zoom_overshoot);
    let Some(ground) = t.screen_to_mercator(anchor) else { return camera };
    match Transform::new(camera, *t.viewport()).center_for(ground, anchor) {
        Some(center) => Camera { center: center.to_lng_lat(), ..camera },
        None => camera,
    }
}

/// iOS-style resistance past a zoom limit: `x′ = (1 − 1/(0.55·x/d + 1))·d` with `d` = 1 level.
fn rubber_band(raw: f64, min: f64, max: f64) -> f64 {
    let resist = |x: f64| 1.0 - 1.0 / (x * 0.55 + 1.0);
    if raw > max {
        max + resist(raw - max)
    } else if raw < min {
        min - resist(min - raw)
    } else {
        raw
    }
}
