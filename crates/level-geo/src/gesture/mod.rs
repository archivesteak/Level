//! Gesture input: the raw-touch recogniser (Android, desktop), platform-recogniser input (iOS), configuration and
//! events.

mod platform;
mod recognizer;

use std::time::Duration;

use glam::DVec2;
use smallvec::SmallVec;

pub use platform::{GesturePhase, PlatformGesture};
pub use recognizer::GestureRecognizer;

use crate::easing::Easing;
use crate::math::finite_clamp;
use crate::momentum::FlingModel;

/// Degrees of pitch per logical px of two-finger vertical drag (dragging up tilts the map away).
pub const PITCH_DEGREES_PER_PX: f64 = 0.5;

/// Which gestures are recognised.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GestureFlags {
    /// One- and two-finger drag.
    pub pan: bool,
    /// Pinch zoom.
    pub zoom: bool,
    /// Two-finger rotation.
    pub rotate: bool,
    /// Two-finger vertical drag tilts the map. Off by default.
    pub pitch: bool,
    /// Double tap zooms in one level.
    pub double_tap_zoom: bool,
    /// Two-finger tap zooms out one level.
    pub two_finger_tap_zoom: bool,
    /// Double tap and drag zooms (one-finger zoom).
    pub quick_zoom: bool,
}

impl Default for GestureFlags {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl GestureFlags {
    /// Everything but pitch (the default).
    pub const DEFAULT: Self = Self {
        pan: true,
        zoom: true,
        rotate: true,
        pitch: false,
        double_tap_zoom: true,
        two_finger_tap_zoom: true,
        quick_zoom: true,
    };

    /// Every gesture on.
    pub const ALL: Self = Self {
        pan: true,
        zoom: true,
        rotate: true,
        pitch: true,
        double_tap_zoom: true,
        two_finger_tap_zoom: true,
        quick_zoom: true,
    };

    /// Every gesture off (taps and long presses are still reported).
    pub const NONE: Self = Self {
        pan: false,
        zoom: false,
        rotate: false,
        pitch: false,
        double_tap_zoom: false,
        two_finger_tap_zoom: false,
        quick_zoom: false,
    };
}

/// Which vertical drag direction zooms in during a one-finger (double-tap-and-drag) zoom.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QuickZoomDirection {
    /// Android (Google Maps): dragging down zooms in.
    DownZoomsIn,
    /// iOS (Apple Maps): dragging up zooms in.
    UpZoomsIn,
}

/// How far a one-finger zoom zooms per unit of drag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum QuickZoomSensitivity {
    /// Android `ScaleGestureDetector`'s anchored ("quick scale") mode. The span is `2·|y − y_anchor|`; nothing
    /// happens until it exceeds twice the touch slop; after that each move scales by `1 + ½·(span/previous − 1)`
    /// (inverted above the anchor). The rate grows near the anchor, as on stock Android.
    AndroidSpan,
    /// A constant rate: one zoom level per `px_per_level` logical px of vertical drag (iOS: about 100 pt).
    Linear {
        /// Logical px of drag per zoom level.
        px_per_level: f64,
    },
}

/// What happens when a zoom gesture reaches the zoom limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ZoomLimitBehavior {
    /// Stop hard at the limit (Android).
    Clamp,
    /// Resist past the limit, `x′ = (1 − 1/(0.55·x/d + 1))·d` with `d` = 1 zoom level, and spring back on release
    /// (iOS).
    RubberBand,
}

/// Gesture thresholds and platform feel. Lengths are logical px, velocities logical px per second.
///
/// [`Default`] is [`GestureConfig::android`] with stock `ViewConfiguration` values; hosts should pass the device's
/// real `ViewConfiguration` values converted to logical px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GestureConfig {
    /// Movement below this is not a drag (`ViewConfiguration.getScaledTouchSlop`, 8 dp).
    pub touch_slop: f64,
    /// A second tap must start within this time after the first ends (300 ms).
    pub double_tap_timeout: Duration,
    /// …and no sooner than this (40 ms).
    pub double_tap_min_time: Duration,
    /// …and within this distance of the first (100 dp).
    pub double_tap_slop: f64,
    /// A press held this long without moving is a long press (400 ms).
    pub long_press_timeout: Duration,
    /// Slower releases do not fling (50 dp/s).
    pub min_fling_velocity: f64,
    /// Fling velocity is clamped to this (8000 dp/s).
    pub max_fling_velocity: f64,
    /// A two-finger tap must be over within this time of the first touch (150 ms).
    pub two_finger_tap_timeout: Duration,
    /// …with no finger moving further than this (5 dp).
    pub two_finger_tap_slop: f64,
    /// Rotation starts once the fingers have turned this far, in degrees (15.3°).
    pub rotation_threshold_deg: f64,
    /// On release, a bearing within this many degrees of north snaps to north (7°).
    pub snap_to_north_deg: f64,
    /// Pinch zoom starts once the finger span has changed by this much (7 dp).
    pub zoom_start_span: f64,
    /// Which gestures are on.
    pub enabled: GestureFlags,
    /// One-finger zoom direction.
    pub quick_zoom_direction: QuickZoomDirection,
    /// One-finger zoom rate.
    pub quick_zoom_sensitivity: QuickZoomSensitivity,
    /// Pan momentum model.
    pub fling: FlingModel,
    /// Behaviour at the zoom limits.
    pub zoom_limits: ZoomLimitBehavior,
    /// Default easing for camera animations (double-tap zoom, `ease_to` without an easing, snap to north).
    pub easing: Easing,
}

impl Default for GestureConfig {
    fn default() -> Self {
        Self::android()
    }
}

impl GestureConfig {
    /// Stock Android: AOSP `ViewConfiguration` values, `OverScroller` flings, hard zoom limits, Material easing,
    /// and one-finger zoom as `ScaleGestureDetector` does it (drag down to zoom in).
    #[must_use]
    pub const fn android() -> Self {
        Self {
            touch_slop: 8.0,
            double_tap_timeout: Duration::from_millis(300),
            double_tap_min_time: Duration::from_millis(40),
            double_tap_slop: 100.0,
            long_press_timeout: Duration::from_millis(400),
            min_fling_velocity: 50.0,
            max_fling_velocity: 8000.0,
            two_finger_tap_timeout: Duration::from_millis(150),
            two_finger_tap_slop: 5.0,
            rotation_threshold_deg: 15.3,
            snap_to_north_deg: 7.0,
            zoom_start_span: 7.0,
            enabled: GestureFlags::DEFAULT,
            quick_zoom_direction: QuickZoomDirection::DownZoomsIn,
            quick_zoom_sensitivity: QuickZoomSensitivity::AndroidSpan,
            fling: FlingModel::AndroidSpline,
            zoom_limits: ZoomLimitBehavior::Clamp,
            easing: Easing::EMPHASIZED_DECELERATE,
        }
    }

    /// iOS feel: `UIScrollView` deceleration, rubber-banded zoom limits, a critically damped spring for animations,
    /// and one-finger zoom as in Apple Maps (drag up to zoom in, about one level per 100 pt). Thresholds for
    /// recognition come from UIKit, so the raw-touch values here matter only if the raw recogniser is used.
    #[must_use]
    pub const fn ios() -> Self {
        Self {
            quick_zoom_direction: QuickZoomDirection::UpZoomsIn,
            quick_zoom_sensitivity: QuickZoomSensitivity::Linear { px_per_level: 100.0 },
            fling: FlingModel::IOS,
            zoom_limits: ZoomLimitBehavior::RubberBand,
            easing: Easing::SPRING,
            ..Self::android()
        }
    }

    /// A configuration the recogniser can always use: lengths finite and non-negative (non-finite values take the
    /// Android default), fling velocities ordered, angles within 0..=180°, and a positive one-finger zoom rate.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        let d = Self::android();
        let length = |v: f64, fallback: f64| finite_clamp(v, 0.0, 10_000.0, fallback);
        let angle = |v: f64, fallback: f64| finite_clamp(v, 0.0, 180.0, fallback);
        let min_fling = finite_clamp(self.min_fling_velocity, 0.0, 1.0e6, d.min_fling_velocity);
        let max_fling = finite_clamp(self.max_fling_velocity, min_fling, 1.0e6, d.max_fling_velocity.max(min_fling));
        let quick_zoom_sensitivity = match self.quick_zoom_sensitivity {
            QuickZoomSensitivity::Linear { px_per_level } => {
                QuickZoomSensitivity::Linear { px_per_level: finite_clamp(px_per_level, 1.0, 10_000.0, 100.0) }
            }
            QuickZoomSensitivity::AndroidSpan => QuickZoomSensitivity::AndroidSpan,
        };
        let fling = match self.fling {
            FlingModel::IosDecay { deceleration_rate } => {
                FlingModel::IosDecay { deceleration_rate: finite_clamp(deceleration_rate, 0.5, 0.999_99, 0.998) }
            }
            FlingModel::AndroidSpline => FlingModel::AndroidSpline,
        };
        Self {
            touch_slop: length(self.touch_slop, d.touch_slop),
            double_tap_slop: length(self.double_tap_slop, d.double_tap_slop),
            min_fling_velocity: min_fling,
            max_fling_velocity: max_fling,
            two_finger_tap_slop: length(self.two_finger_tap_slop, d.two_finger_tap_slop),
            rotation_threshold_deg: angle(self.rotation_threshold_deg, d.rotation_threshold_deg),
            snap_to_north_deg: angle(self.snap_to_north_deg, d.snap_to_north_deg),
            zoom_start_span: length(self.zoom_start_span, d.zoom_start_span),
            quick_zoom_sensitivity,
            fling,
            ..*self
        }
    }
}

/// A touch event phase, mirroring Android's `MotionEvent` actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TouchKind {
    /// The first pointer went down (`ACTION_DOWN`).
    Down,
    /// Another pointer went down (`ACTION_POINTER_DOWN`); `action_pointer_id` names it.
    PointerDown,
    /// Pointers moved (`ACTION_MOVE`), possibly with batched history.
    Move,
    /// A pointer went up while others stay (`ACTION_POINTER_UP`); `action_pointer_id` names it.
    PointerUp,
    /// The last pointer went up (`ACTION_UP`).
    Up,
    /// The gesture was taken away (`ACTION_CANCEL`), e.g. by a parent view.
    Cancel,
}

/// One pointer's position, in logical px from the viewport's top-left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pointer {
    /// Stable id while the pointer is down (`MotionEvent.getPointerId`).
    pub id: u32,
    /// Horizontal position.
    pub x: f64,
    /// Vertical position (down is positive).
    pub y: f64,
}

impl Pointer {
    /// Creates a pointer sample.
    #[inline]
    #[must_use]
    pub const fn new(id: u32, x: f64, y: f64) -> Self {
        Self { id, x, y }
    }

    /// The position as a vector.
    #[inline]
    #[must_use]
    pub const fn position(&self) -> DVec2 {
        DVec2::new(self.x, self.y)
    }
}

/// Older samples batched into a `Move` (Android's historical samples), oldest first.
///
/// Sample `i` happened at `times_ns[i]` and its positions are `pointers[i·n .. (i+1)·n]`, where `n` is the number
/// of pointers in the event. Flat slices keep FFI simple. Malformed history (lengths that do not match) is
/// truncated to the whole samples present.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TouchHistory<'a> {
    /// Sample times, nanoseconds, on the same clock as the event.
    pub times_ns: &'a [u64],
    /// Positions, `n` per sample.
    pub pointers: &'a [Pointer],
}

/// A touch event from the platform.
///
/// Every event lists **all** pointers currently down, including one going up in `PointerUp`/`Up` (as Android
/// does). Times are nanoseconds on one monotonic clock, shared with [`GestureRecognizer::poll`] and
/// [`CameraController::tick`](crate::CameraController::tick).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TouchEvent<'a> {
    /// What happened.
    pub kind: TouchKind,
    /// When, in nanoseconds.
    pub time_ns: u64,
    /// The pointer going down or up, for `PointerDown` / `PointerUp`.
    pub action_pointer_id: u32,
    /// Every pointer that is down, with its current position.
    pub pointers: &'a [Pointer],
    /// Batched older samples (`Move` only).
    pub history: TouchHistory<'a>,
}

impl<'a> TouchEvent<'a> {
    /// An event without history.
    #[must_use]
    pub const fn new(kind: TouchKind, time_ns: u64, action_pointer_id: u32, pointers: &'a [Pointer]) -> Self {
        Self { kind, time_ns, action_pointer_id, pointers, history: TouchHistory { times_ns: &[], pointers: &[] } }
    }

    /// This event with batched history.
    #[must_use]
    pub const fn with_history(self, times_ns: &'a [u64], pointers: &'a [Pointer]) -> Self {
        Self { history: TouchHistory { times_ns, pointers }, ..self }
    }
}

/// What the recogniser saw. Positions are logical px; angles degrees, clockwise positive on screen; zoom in `log₂`
/// levels (positive zooms in).
///
/// Within one event, continuous deltas are merged and reported after any `…Start`, in the order pan, pinch,
/// rotate, pitch, quick zoom, and before any `…End`. Applying them in order keeps the ground point under the fingers
/// under the fingers: pan moves it from `focus − delta` to `focus`, and pinch and rotate turn about `focus`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GestureEvent {
    /// A drag started (one finger past the touch slop, or two fingers moving together).
    PanStart {
        /// Centroid of the pointers.
        focus: DVec2,
    },
    /// The content under `focus − delta` moved to `focus`.
    Pan {
        /// Movement of the centroid since the last event.
        delta: DVec2,
        /// Current centroid.
        focus: DVec2,
    },
    /// The drag ended.
    PanEnd {
        /// Release velocity in logical px/s, clamped to the maximum fling velocity; zero below the minimum (no
        /// fling).
        velocity: DVec2,
        /// Last centroid.
        focus: DVec2,
    },
    /// A pinch started (span changed past the zoom-start threshold).
    PinchStart {
        /// Centroid of the pointers.
        focus: DVec2,
    },
    /// Zoom by `zoom_delta` levels about `focus`.
    Pinch {
        /// `log₂` of the span ratio.
        zoom_delta: f64,
        /// Current centroid.
        focus: DVec2,
    },
    /// The pinch ended (fewer than two fingers).
    PinchEnd {
        /// Release velocity in zoom levels per second.
        velocity: f64,
        /// Last centroid.
        focus: DVec2,
    },
    /// Rotation started (fingers turned past the threshold; the threshold itself is not applied).
    RotateStart {
        /// Centroid of the pointers.
        focus: DVec2,
    },
    /// The fingers turned by `delta_deg` about `focus`.
    Rotate {
        /// Degrees, clockwise positive on screen.
        delta_deg: f64,
        /// Current centroid.
        focus: DVec2,
    },
    /// Rotation ended.
    RotateEnd {
        /// Release velocity in degrees per second (rotation has no momentum; informational).
        velocity: f64,
        /// Last centroid.
        focus: DVec2,
    },
    /// Two fingers started dragging vertically together.
    PitchStart {
        /// Centroid of the pointers.
        focus: DVec2,
    },
    /// Change the pitch by `delta_deg`.
    Pitch {
        /// Degrees; positive tilts further from straight down.
        delta_deg: f64,
        /// Current centroid.
        focus: DVec2,
    },
    /// The pitch drag ended.
    PitchEnd,
    /// A one-finger zoom (double tap and drag) started.
    QuickZoomStart {
        /// The point zoomed about: where the second tap went down.
        anchor: DVec2,
    },
    /// Zoom by `zoom_delta` levels about `anchor`.
    QuickZoom {
        /// Zoom levels, direction per [`GestureConfig::quick_zoom_direction`].
        zoom_delta: f64,
        /// The point zoomed about.
        anchor: DVec2,
    },
    /// The one-finger zoom ended.
    QuickZoomEnd {
        /// Release velocity in zoom levels per second.
        velocity: f64,
        /// The point zoomed about.
        anchor: DVec2,
    },
    /// A tap ended, immediately. It may still become a double tap; wait for [`Tap`](Self::Tap) to be sure.
    TapUp {
        /// Where the finger went down.
        position: DVec2,
    },
    /// A confirmed single tap: reported once the double-tap timeout passes without a second tap (at once when
    /// double-tap and quick zoom are off).
    Tap {
        /// Where the finger went down.
        position: DVec2,
    },
    /// A double tap (reported when the second tap lifts without dragging).
    DoubleTap {
        /// Where the first tap went down.
        position: DVec2,
    },
    /// Two fingers tapped together.
    TwoFingerTap {
        /// Midpoint of the two fingers.
        focus: DVec2,
    },
    /// One finger was held still for the long-press timeout. Nothing else is recognised until it lifts.
    LongPress {
        /// Where the finger went down.
        position: DVec2,
    },
}

/// The events one input produces: usually none to a few, so they live inline.
pub type GestureEvents = SmallVec<[GestureEvent; 8]>;

/// One-finger zoom state, shared by the raw recogniser and platform (iOS) input.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct QuickZoomTracker {
    anchor_y: f64,
    previous_y: f64,
    previous_span: f64,
}

impl QuickZoomTracker {
    /// Starts at `y` with the anchor (where the second tap went down) at `anchor_y`.
    pub(crate) fn new(anchor_y: f64, y: f64) -> Self {
        Self { anchor_y, previous_y: y, previous_span: 2.0 * (y - anchor_y).abs() }
    }

    /// The zoom change (levels, positive in) for a move to `y`.
    pub(crate) fn step(&mut self, y: f64, config: &GestureConfig) -> f64 {
        let down_zooms_in = match config.quick_zoom_sensitivity {
            QuickZoomSensitivity::AndroidSpan => {
                let span = 2.0 * (y - self.anchor_y).abs();
                let delta = if self.previous_span > 2.0 * config.touch_slop && self.previous_span > 0.0 {
                    // ≥ 0.5, so the logarithm is finite.
                    let factor = 1.0 + 0.5 * (span / self.previous_span - 1.0);
                    let magnitude = factor.log2();
                    if y < self.anchor_y { -magnitude } else { magnitude }
                } else {
                    0.0
                };
                self.previous_span = span;
                delta
            }
            QuickZoomSensitivity::Linear { px_per_level } => (y - self.previous_y) / px_per_level.max(1.0),
        };
        self.previous_y = y;
        let delta = match config.quick_zoom_direction {
            QuickZoomDirection::DownZoomsIn => down_zooms_in,
            QuickZoomDirection::UpZoomsIn => -down_zooms_in,
        };
        if delta.is_finite() { delta } else { 0.0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets() {
        let a = GestureConfig::default();
        assert_eq!(a, GestureConfig::android());
        assert_eq!(a.touch_slop, 8.0);
        assert!(!a.enabled.pitch && a.enabled.rotate);
        let i = GestureConfig::ios();
        assert_eq!(i.zoom_limits, ZoomLimitBehavior::RubberBand);
        assert_eq!(i.quick_zoom_direction, QuickZoomDirection::UpZoomsIn);
        assert_eq!(GestureFlags::default(), GestureConfig::android().enabled);
    }

    #[test]
    fn sanitize() {
        let bad = GestureConfig {
            touch_slop: f64::NAN,
            min_fling_velocity: 900.0,
            max_fling_velocity: 10.0,
            rotation_threshold_deg: -4.0,
            quick_zoom_sensitivity: QuickZoomSensitivity::Linear { px_per_level: 0.0 },
            fling: FlingModel::IosDecay { deceleration_rate: 7.0 },
            ..GestureConfig::android()
        }
        .sanitized();
        assert_eq!(bad.touch_slop, 8.0);
        assert!(bad.max_fling_velocity >= bad.min_fling_velocity);
        assert_eq!(bad.rotation_threshold_deg, 0.0);
        assert_eq!(bad.quick_zoom_sensitivity, QuickZoomSensitivity::Linear { px_per_level: 1.0 });
        assert_eq!(bad.fling, FlingModel::IosDecay { deceleration_rate: 0.999_99 });
    }

    #[test]
    fn quick_zoom_android_span() {
        let config = GestureConfig::android();
        let mut q = QuickZoomTracker::new(500.0, 520.0);
        // Dragging down (away from the anchor, below it) zooms in; each step ≈ ½·log₂ of the span ratio.
        let dz = q.step(560.0, &config);
        assert!((dz - (1.0f64 + 0.5 * (120.0 / 40.0 - 1.0)).log2()).abs() < 1e-12 && dz > 0.0);
        // Dragging back up zooms out.
        assert!(q.step(540.0, &config) < 0.0);
        // Crossing above the anchor: moving up keeps zooming out; within the slop nothing happens.
        let mut q = QuickZoomTracker::new(500.0, 505.0);
        assert_eq!(q.step(498.0, &config), 0.0);
        let mut q = QuickZoomTracker::new(500.0, 480.0);
        assert!(q.step(440.0, &config) < 0.0);
        assert!(q.step(470.0, &config) > 0.0);
    }

    #[test]
    fn quick_zoom_linear_ios() {
        let config = GestureConfig::ios();
        let mut q = QuickZoomTracker::new(300.0, 300.0);
        assert!((q.step(200.0, &config) - 1.0).abs() < 1e-12, "up 100 pt zooms in one level");
        assert!((q.step(250.0, &config) + 0.5).abs() < 1e-12);
    }
}
