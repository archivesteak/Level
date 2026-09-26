//! The camera beyond jumps: animations, fits, padding, constraints, gestures, and projection (`docs/PLAN.md` §4.13).
//! Every call applies at once on the caller's thread: `lvl_map_camera`, `lvl_map_project` and `lvl_map_unproject`
//! see it straight away.

use std::time::Duration;

use level::{
    CameraConstraints, DVec2, EaseOptions, EdgeInsets, FlyOptions, GestureFlags, LngLat, LngLatBounds, Transition,
};

use super::{LvlCamera, LvlMap, guard};

/// Space the app's UI covers on each side of a map, in points: fits keep clear of it, and the camera's centre is the
/// centre of the rest.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LvlInsets {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

impl From<LvlInsets> for EdgeInsets {
    fn from(i: LvlInsets) -> Self {
        EdgeInsets::new(i.top, i.right, i.bottom, i.left)
    }
}

/// How a camera move gets there.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LvlTransition {
    /// At once.
    Jump = 0,
    /// Eased, with the platform's curve.
    Ease = 1,
    /// Zooming out and back in on the way for long distances (van Wijk–Nuij).
    Fly = 2,
}

/// The transition `kind` taking `duration_ms` (0: the platform's default ease, or a flight's natural length).
fn transition(kind: LvlTransition, duration_ms: u32) -> Transition {
    let duration = (duration_ms > 0).then(|| Duration::from_millis(u64::from(duration_ms)));
    match kind {
        LvlTransition::Jump => Transition::Jump,
        LvlTransition::Ease => Transition::Ease(EaseOptions { duration, ..EaseOptions::default() }),
        LvlTransition::Fly => Transition::Fly(FlyOptions { duration, ..FlyOptions::default() }),
    }
}

/// Eases to `camera` over `duration_ms` (0: the platform's default), with the platform's curve. Stops other animations
/// and momentum; a touch stops it.
///
/// # Safety
/// `map` must be a live map; `camera` null (ignored) or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_ease_to(map: *const LvlMap, camera: *const LvlCamera, duration_ms: u32) {
    guard((), || {
        // SAFETY: guaranteed by the caller.
        let Some(camera) = (unsafe { camera.as_ref() }) else { return };
        let Transition::Ease(options) = transition(LvlTransition::Ease, duration_ms) else { return };
        // SAFETY: guaranteed by the caller.
        unsafe { &*map }.map.ease_to((*camera).into(), options);
    });
}

/// Flies to `camera`, zooming out and back in on the way for long distances, over `duration_ms` (0: by distance).
/// Stops other animations and momentum; a touch stops it.
///
/// # Safety
/// `map` must be a live map; `camera` null (ignored) or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_fly_to(map: *const LvlMap, camera: *const LvlCamera, duration_ms: u32) {
    guard((), || {
        // SAFETY: guaranteed by the caller.
        let Some(camera) = (unsafe { camera.as_ref() }) else { return };
        let Transition::Fly(options) = transition(LvlTransition::Fly, duration_ms) else { return };
        // SAFETY: guaranteed by the caller.
        unsafe { &*map }.map.fly_to((*camera).into(), options);
    });
}

/// Moves so that the bounds `west`, `south`, `east`, `north` (degrees; `west` > `east` crosses the antimeridian) fit
/// the view inside the camera's padding plus `padding` (null: none), keeping the bearing, without pitch.
///
/// # Safety
/// `map` must be a live map; `padding` null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_fit_bounds(
    map: *const LvlMap,
    west: f64,
    south: f64,
    east: f64,
    north: f64,
    padding: *const LvlInsets,
    kind: LvlTransition,
    duration_ms: u32,
) {
    guard((), || {
        let bounds = LngLatBounds { west, south, east, north };
        // SAFETY: guaranteed by the caller.
        let padding = unsafe { padding.as_ref() }.copied().unwrap_or_default().into();
        // SAFETY: guaranteed by the caller.
        unsafe { &*map }.map.fit_bounds(&bounds, padding, transition(kind, duration_ms));
    });
}

/// Like `lvl_map_fit_bounds` around `count` points, `lng_lat` holding longitude and latitude in turn. Returns false,
/// and does nothing, if none is finite.
///
/// # Safety
/// `map` must be a live map; `lng_lat` valid for `2 × count` doubles (or null with `count` 0); `padding` null or
/// valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_fit_points(
    map: *const LvlMap,
    lng_lat: *const f64,
    count: usize,
    padding: *const LvlInsets,
    kind: LvlTransition,
    duration_ms: u32,
) -> bool {
    guard(false, || {
        if lng_lat.is_null() || count == 0 {
            return false;
        }
        // SAFETY: guaranteed by the caller.
        let values = unsafe { std::slice::from_raw_parts(lng_lat, count.saturating_mul(2)) };
        let points: Vec<LngLat> = values.chunks_exact(2).map(|p| LngLat::new(p[0], p[1])).collect();
        // SAFETY: guaranteed by the caller.
        let padding = unsafe { padding.as_ref() }.copied().unwrap_or_default().into();
        // SAFETY: guaranteed by the caller.
        unsafe { &*map }.map.fit_points(&points, padding, transition(kind, duration_ms))
    })
}

/// Sets the space the app's UI covers (null: none). The camera stays, so the map shifts by the change. Stops
/// animations and momentum.
///
/// # Safety
/// `map` must be a live map; `padding` null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_set_padding(map: *const LvlMap, padding: *const LvlInsets) {
    guard((), || {
        // SAFETY: guaranteed by the caller.
        let padding = unsafe { padding.as_ref() }.copied().unwrap_or_default().into();
        // SAFETY: guaranteed by the caller.
        unsafe { &*map }.map.set_padding(padding);
    });
}

/// Stops any animation, momentum or spring where it is.
///
/// # Safety
/// `map` must be a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_cancel_transitions(map: *const LvlMap) {
    // SAFETY: guaranteed by the caller.
    guard((), || unsafe { &*map }.map.cancel_transitions());
}

/// Limits for the camera.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LvlConstraints {
    pub min_zoom: f64,
    pub max_zoom: f64,
    /// Degrees.
    pub min_pitch: f64,
    pub max_pitch: f64,
    /// When set, the camera's centre stays inside `west`, `south`, `east`, `north` (degrees).
    pub has_bounds: bool,
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

impl From<LvlConstraints> for CameraConstraints {
    fn from(c: LvlConstraints) -> Self {
        CameraConstraints {
            min_zoom: c.min_zoom,
            max_zoom: c.max_zoom,
            min_pitch: c.min_pitch,
            max_pitch: c.max_pitch,
            bounds: c.has_bounds.then_some(LngLatBounds { west: c.west, south: c.south, east: c.east, north: c.north }),
        }
    }
}

impl From<CameraConstraints> for LvlConstraints {
    fn from(c: CameraConstraints) -> Self {
        let b = c.bounds.unwrap_or_default();
        Self {
            min_zoom: c.min_zoom,
            max_zoom: c.max_zoom,
            min_pitch: c.min_pitch,
            max_pitch: c.max_pitch,
            has_bounds: c.bounds.is_some(),
            west: b.west,
            south: b.south,
            east: b.east,
            north: b.north,
        }
    }
}

/// Limits the camera (out-of-range and reversed limits are fixed); it moves inside them at once.
///
/// # Safety
/// `map` must be a live map; `constraints` null (ignored) or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_set_constraints(map: *const LvlMap, constraints: *const LvlConstraints) {
    guard((), || {
        // SAFETY: guaranteed by the caller.
        if let Some(constraints) = unsafe { constraints.as_ref() } {
            // SAFETY: guaranteed by the caller.
            unsafe { &*map }.map.set_constraints((*constraints).into());
        }
    });
}

/// Writes the camera's limits to `out`. Returns false (and leaves `out` alone) if `out` is null.
///
/// # Safety
/// `map` must be a live map; `out` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_constraints(map: *const LvlMap, out: *mut LvlConstraints) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let Some(out) = (unsafe { out.as_mut() }) else { return false };
        // SAFETY: guaranteed by the caller.
        *out = unsafe { &*map }.map.constraints().into();
        true
    })
}

/// Gestures, as bits of `lvl_map_set_gestures`.
pub const LVL_GESTURE_PAN: u32 = 1;
pub const LVL_GESTURE_ZOOM: u32 = 1 << 1;
pub const LVL_GESTURE_ROTATE: u32 = 1 << 2;
pub const LVL_GESTURE_PITCH: u32 = 1 << 3;
pub const LVL_GESTURE_DOUBLE_TAP_ZOOM: u32 = 1 << 4;
pub const LVL_GESTURE_TWO_FINGER_TAP_ZOOM: u32 = 1 << 5;
pub const LVL_GESTURE_QUICK_ZOOM: u32 = 1 << 6;

const FLAGS: [u32; 7] = [
    LVL_GESTURE_PAN,
    LVL_GESTURE_ZOOM,
    LVL_GESTURE_ROTATE,
    LVL_GESTURE_PITCH,
    LVL_GESTURE_DOUBLE_TAP_ZOOM,
    LVL_GESTURE_TWO_FINGER_TAP_ZOOM,
    LVL_GESTURE_QUICK_ZOOM,
];

fn flag_fields(flags: &mut GestureFlags) -> [&mut bool; 7] {
    let GestureFlags { pan, zoom, rotate, pitch, double_tap_zoom, two_finger_tap_zoom, quick_zoom } = flags;
    [pan, zoom, rotate, pitch, double_tap_zoom, two_finger_tap_zoom, quick_zoom]
}

/// Turns gestures on and off: `flags` is the `LVL_GESTURE_*` bits of those on (the default is every one but pitch).
/// Taps and long presses are always reported.
///
/// # Safety
/// `map` must be a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_set_gestures(map: *const LvlMap, flags: u32) {
    guard((), || {
        // SAFETY: guaranteed by the caller.
        let map = &unsafe { &*map }.map;
        let mut config = map.gestures();
        for (field, bit) in flag_fields(&mut config.enabled).into_iter().zip(FLAGS) {
            *field = flags & bit != 0;
        }
        map.set_gestures(config);
    });
}

/// The `LVL_GESTURE_*` bits of the gestures that are on.
///
/// # Safety
/// `map` must be a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_gestures(map: *const LvlMap) -> u32 {
    guard(0, || {
        // SAFETY: guaranteed by the caller.
        let mut enabled = unsafe { &*map }.map.gestures().enabled;
        flag_fields(&mut enabled).into_iter().zip(FLAGS).filter(|(on, _)| **on).fold(0, |bits, (_, bit)| bits | bit)
    })
}

/// Where `lng`, `lat` is on screen now, in points from the map's top-left, into `x`, `y`. Returns false (and leaves them
/// alone) when the point is behind the camera or an output is null.
///
/// # Safety
/// `map` must be a live map; `x` and `y` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_project(map: *const LvlMap, lng: f64, lat: f64, x: *mut f64, y: *mut f64) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let (Some(x), Some(y)) = (unsafe { x.as_mut() }, unsafe { y.as_mut() }) else { return false };
        // SAFETY: guaranteed by the caller.
        let Some(p) = unsafe { &*map }.map.project(LngLat::new(lng, lat)) else { return false };
        (*x, *y) = (p.x, p.y);
        true
    })
}

/// The point on the map at `x`, `y` (points from the map's top-left), into `lng`, `lat`. Returns false (and leaves them
/// alone) above the horizon or when an output is null.
///
/// # Safety
/// `map` must be a live map; `lng` and `lat` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_unproject(map: *const LvlMap, x: f64, y: f64, lng: *mut f64, lat: *mut f64) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let (Some(lng), Some(lat)) = (unsafe { lng.as_mut() }, unsafe { lat.as_mut() }) else { return false };
        // SAFETY: guaranteed by the caller.
        let Some(p) = unsafe { &*map }.map.unproject(DVec2::new(x, y)) else { return false };
        (*lng, *lat) = (p.lng, p.lat);
        true
    })
}

/// Writes the smallest bounds holding everything in view to `out`: west, south, east, north (degrees). Returns false
/// if `out` is null.
///
/// # Safety
/// `map` must be a live map; `out` null or writable for 4 doubles.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_visible_bounds(map: *const LvlMap, out: *mut f64) -> bool {
    guard(false, || {
        if out.is_null() {
            return false;
        }
        // SAFETY: guaranteed by the caller.
        let b = unsafe { &*map }.map.visible_bounds();
        // SAFETY: guaranteed by the caller.
        unsafe { std::slice::from_raw_parts_mut(out, 4) }.copy_from_slice(&[b.west, b.south, b.east, b.north]);
        true
    })
}
