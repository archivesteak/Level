//! Level geo and camera maths: Web Mercator, tiles, camera, projection, tile cover, animations, gestures and
//! momentum.
//!
//! Everything is f64 and in **logical px** (dp on Android, points on iOS); the pixel ratio only matters to the
//! renderer and to Android fling physics. Zoom follows the 512-px tile convention: the world is
//! `512 · 2^zoom` logical px wide, for zoom 0–22.
//!
//! - **Coordinates**: [`LngLat`], [`LngLatBounds`] (antimeridian-aware), [`MercatorPoint`] (normalised, `y` south),
//!   [`TileId`] and [`WrappedTileId`] (world copies).
//! - **Camera**: [`Camera`] (centre, zoom, bearing, pitch, padding), [`Viewport`], [`EdgeInsets`],
//!   [`CameraConstraints`].
//! - **[`Transform`]**: projection and unprojection with bearing and perspective pitch, per-tile GPU matrices built
//!   in f64 relative to the camera (exact at zoom 22), tile cover ([`Transform::covering_tiles`]), visible bounds.
//! - **Fitting**: [`fit_bounds`], [`fit_points`].
//! - **Animation**: [`Easing`] (cubic Bézier, springs), [`CameraAnimation`] (ease, ease around a point, van
//!   Wijk–Nuij fly), sampled by absolute time.
//! - **Gestures**: [`GestureRecognizer`] for raw touches (Android, desktop), [`PlatformGesture`] for UIKit
//!   recognisers (iOS), [`VelocityTracker`] (LSQ2), and momentum ([`AndroidFling`], [`Decay`]).
//! - **[`CameraController`]**: ties it together for one map.
//!
//! Nothing here panics on bad input: NaN and infinite values are sanitised at every boundary, and cameras are always
//! finite.
//!
//! ```
//! use level_geo::{Camera, LngLat, TileCoverOptions, Transform, Viewport};
//!
//! let camera = Camera::new(LngLat::new(-122.679, 45.519), 14.3).with_bearing(30.0);
//! let transform = Transform::new(camera, Viewport::new(412.0, 915.0, 2.625));
//! let tiles = transform.covering_tiles(&TileCoverOptions { max_zoom: 14, ..Default::default() });
//! assert_eq!(tiles[0].id.z, 14);
//! let matrix = transform.tile_matrix(tiles[0], 4096); // column-major, for the GPU
//! let centre = transform.project(camera.center);
//! assert!((centre - transform.focal_point()).length() < 1e-6);
//! # let _ = matrix;
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod animation;
mod camera;
mod controller;
mod coords;
mod cover;
mod easing;
mod fit;
mod gesture;
mod math;
mod momentum;
mod tile;
mod transform;
mod velocity;

#[cfg(test)]
mod tests;

pub use animation::{
    CameraAnimation, DEFAULT_EASE_DURATION, EaseOptions, FLY_MAX_DURATION, FLY_MIN_DURATION, FLY_RHO, FLY_SPEED,
    FlyOptions,
};
pub use camera::{Camera, CameraConstraints, DEFAULT_MAX_PITCH, EdgeInsets, MAX_PITCH, MAX_VIEWPORT_SIZE, Viewport};
pub use controller::{CameraController, ChangeReason, ControllerEvent, Transition};
pub use coords::{
    EARTH_CIRCUMFERENCE_M, EARTH_RADIUS_M, LngLat, LngLatBounds, MAX_LATITUDE, MAX_ZOOM, MIN_ZOOM, MercatorPoint,
    TILE_SIZE, meters_per_pixel, world_size,
};
pub use cover::{MAX_COVER_TILES, TileCoverOptions};
pub use easing::{CubicBezier, Easing, Spring};
pub use fit::{fit_bounds, fit_points};
pub use gesture::{
    GestureConfig, GestureEvent, GestureEvents, GestureFlags, GesturePhase, GestureRecognizer, PITCH_DEGREES_PER_PX,
    PlatformGesture, Pointer, QuickZoomDirection, QuickZoomSensitivity, TouchEvent, TouchHistory, TouchKind,
    ZoomLimitBehavior,
};
pub use math::{shortest_angle_delta, wrap_degrees};
pub use momentum::{
    ANDROID_FRICTION, ANDROID_INFLEXION, AndroidFling, Decay, Fling, FlingModel, IOS_DECELERATION_RATE, IOS_STOP_SPEED,
    MAX_ZOOM_FLING_VELOCITY, ZOOM_DECELERATION_RATE, ZOOM_STOP_SPEED,
};
pub use tile::{TileId, WrappedTileId};
pub use transform::{FIELD_OF_VIEW_DEG, MAX_DISTANCE_RATIO, Transform};
pub use velocity::{VELOCITY_HORIZON_NS, VELOCITY_MAX_SAMPLES, VELOCITY_STOP_GAP_NS, VelocityTracker};

/// Re-exported so callers can name the vector and matrix types used throughout the API.
pub use glam::{DMat3, DVec2, DVec3};
