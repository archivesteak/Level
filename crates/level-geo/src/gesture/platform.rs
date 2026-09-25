//! Input from platform gesture recognisers (UIKit on iOS).

use glam::DVec2;

/// A recogniser's state, as UIKit reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GesturePhase {
    /// Recognised (`.began`).
    Began,
    /// Updated (`.changed`).
    Changed,
    /// Finished normally (`.ended`): momentum may follow.
    Ended,
    /// Taken away (`.cancelled` / `.failed`): no momentum.
    Cancelled,
}

impl GesturePhase {
    /// Whether this phase finishes the gesture.
    #[must_use]
    pub const fn is_final(self) -> bool {
        matches!(self, Self::Ended | Self::Cancelled)
    }
}

/// One callback from a platform gesture recogniser, in logical px (points).
///
/// Cumulative values (translation, scale, rotation) are measured from the gesture's start, as UIKit reports them
/// when they are never reset; the controller turns them into deltas, so a dropped callback loses nothing.
/// Continuous gestures may be recognised simultaneously (pan with pinch and rotate): pan carries the translation,
/// pinch and rotation turn about their own `location`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PlatformGesture {
    /// A finger touched the map (`touchesBegan`): stops animations and momentum at once, as `UIScrollView` does.
    TouchDown {
        /// Where the finger went down.
        location: DVec2,
    },
    /// `UIPanGestureRecognizer`.
    Pan {
        /// Recogniser state.
        phase: GesturePhase,
        /// `location(in:)`: the touches' centroid.
        location: DVec2,
        /// `translation(in:)` since the gesture began.
        translation: DVec2,
        /// `velocity(in:)`, points per second.
        velocity: DVec2,
    },
    /// `UIPinchGestureRecognizer`.
    Pinch {
        /// Recogniser state.
        phase: GesturePhase,
        /// `location(in:)`: the touches' centroid.
        location: DVec2,
        /// `scale` since the gesture began (1 = unchanged).
        scale: f64,
        /// `velocity`, scale factor per second.
        velocity: f64,
    },
    /// `UIRotationGestureRecognizer`.
    Rotate {
        /// Recogniser state.
        phase: GesturePhase,
        /// `location(in:)`: the touches' centroid.
        location: DVec2,
        /// `rotation` since the gesture began, radians, clockwise positive on screen.
        rotation: f64,
        /// `velocity`, radians per second (rotation has no momentum; unused).
        velocity: f64,
    },
    /// Two-finger vertical pan (a `UIPanGestureRecognizer` requiring two touches) that tilts the map.
    Pitch {
        /// Recogniser state.
        phase: GesturePhase,
        /// Vertical translation since the gesture began (down positive).
        translation: f64,
    },
    /// One-finger zoom: a double-tap-and-drag recogniser (`UILongPressGestureRecognizer` with
    /// `numberOfTapsRequired = 1`, `minimumPressDuration = 0`).
    OneFingerZoom {
        /// Recogniser state.
        phase: GesturePhase,
        /// The finger's current position; the position at `Began` is the zoom anchor.
        location: DVec2,
    },
    /// `UITapGestureRecognizer` fired. A single tap should be configured to wait for the double tap to fail, so it
    /// arrives confirmed.
    Tap {
        /// Where the tap happened.
        location: DVec2,
        /// Number of taps (1 or 2).
        taps: u8,
        /// Number of fingers (1 or 2).
        touches: u8,
    },
    /// `UILongPressGestureRecognizer` (only `Began` matters).
    LongPress {
        /// Recogniser state.
        phase: GesturePhase,
        /// Where the finger is.
        location: DVec2,
    },
}
