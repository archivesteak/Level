//! JNI for the camera beyond jumps, projection, and markers (`docs/PLAN.md` §4.13), mirroring `capi/camera.rs` and
//! `capi/markers.rs`. Everything applies at once on the calling (UI) thread.

use std::time::Duration;

use jni::EnvUnowned;
use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{JClass, JDoubleArray, JFloatArray, JIntArray, JLongArray, JString};
use jni::sys::{jboolean, jdouble, jint, jlong};
use level::{
    Camera, CameraConstraints, DVec2, EaseOptions, EdgeInsets, FlyOptions, LngLat, LngLatBounds, Marker, MarkerContent,
    MarkerId, Transition,
};

use super::map;

/// `mapId(map)`: the id events carry.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapId(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
) -> jlong {
    // SAFETY: live map handle.
    unsafe { map(handle) }.map.id().0 as jlong
}

/// The camera at `lng`, `lat`, `zoom`, `bearing`, `pitch`, keeping the padding the app set.
fn camera(handle: jlong, lng: f64, lat: f64, zoom: f64, bearing: f64, pitch: f64) -> Camera {
    // SAFETY: live map handle.
    let padding = unsafe { map(handle) }.map.camera().padding;
    Camera::new(LngLat::new(lng, lat), zoom).with_bearing(bearing).with_pitch(pitch).with_padding(padding)
}

fn duration(ms: jint) -> Option<Duration> {
    (ms > 0).then(|| Duration::from_millis(ms as u64))
}

/// `transition`: 0 jump, 1 ease, 2 fly; `ms` 0 is the default length.
fn transition(kind: jint, ms: jint) -> Transition {
    match kind {
        1 => Transition::Ease(EaseOptions { duration: duration(ms), ..EaseOptions::default() }),
        2 => Transition::Fly(FlyOptions { duration: duration(ms), ..FlyOptions::default() }),
        _ => Transition::Jump,
    }
}

/// `mapEaseTo(map, lng, lat, zoom, bearing, pitch, durationMs)`: 0 ms is the platform's default.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapEaseTo(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
    lng: jdouble,
    lat: jdouble,
    zoom: jdouble,
    bearing: jdouble,
    pitch: jdouble,
    duration_ms: jint,
) {
    let options = EaseOptions { duration: duration(duration_ms), ..EaseOptions::default() };
    // SAFETY: live map handle.
    unsafe { map(handle) }.map.ease_to(camera(handle, lng, lat, zoom, bearing, pitch), options);
}

/// `mapFlyTo(map, lng, lat, zoom, bearing, pitch, durationMs)`: 0 ms goes by the distance.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapFlyTo(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
    lng: jdouble,
    lat: jdouble,
    zoom: jdouble,
    bearing: jdouble,
    pitch: jdouble,
    duration_ms: jint,
) {
    let options = FlyOptions { duration: duration(duration_ms), ..FlyOptions::default() };
    // SAFETY: live map handle.
    unsafe { map(handle) }.map.fly_to(camera(handle, lng, lat, zoom, bearing, pitch), options);
}

/// `mapFitBounds(map, west, south, east, north, top, right, bottom, left, transition, durationMs)`: padding in dp.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapFitBounds(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
    west: jdouble,
    south: jdouble,
    east: jdouble,
    north: jdouble,
    top: jdouble,
    right: jdouble,
    bottom: jdouble,
    left: jdouble,
    kind: jint,
    duration_ms: jint,
) {
    let bounds = LngLatBounds { west, south, east, north };
    let padding = EdgeInsets::new(top, right, bottom, left);
    // SAFETY: live map handle.
    unsafe { map(handle) }.map.fit_bounds(&bounds, padding, transition(kind, duration_ms));
}

/// `mapFitPoints(map, lngLat, top, right, bottom, left, transition, durationMs)`: `lngLat` holds longitude and latitude
/// in turn. False if no point is finite.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapFitPoints<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    lng_lat: JDoubleArray<'caller>,
    top: jdouble,
    right: jdouble,
    bottom: jdouble,
    left: jdouble,
    kind: jint,
    duration_ms: jint,
) -> jboolean {
    env.with_env(|env| -> jni::errors::Result<bool> {
        let mut values = vec![0.0; lng_lat.len(env)?];
        lng_lat.get_region(env, 0, &mut values)?;
        let points: Vec<LngLat> = values.chunks_exact(2).map(|p| LngLat::new(p[0], p[1])).collect();
        let padding = EdgeInsets::new(top, right, bottom, left);
        // SAFETY: live map handle.
        Ok(unsafe { map(handle) }.map.fit_points(&points, padding, transition(kind, duration_ms)))
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapSetPadding(map, top, right, bottom, left)`: dp.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapSetPadding(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
    top: jdouble,
    right: jdouble,
    bottom: jdouble,
    left: jdouble,
) {
    // SAFETY: live map handle.
    unsafe { map(handle) }.map.set_padding(EdgeInsets::new(top, right, bottom, left));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapCancelTransitions(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
) {
    // SAFETY: live map handle.
    unsafe { map(handle) }.map.cancel_transitions();
}

/// `mapSetConstraints(map, minZoom, maxZoom, minPitch, maxPitch, hasBounds, west, south, east, north)`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapSetConstraints(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
    min_zoom: jdouble,
    max_zoom: jdouble,
    min_pitch: jdouble,
    max_pitch: jdouble,
    has_bounds: jboolean,
    west: jdouble,
    south: jdouble,
    east: jdouble,
    north: jdouble,
) {
    let bounds = has_bounds.then_some(LngLatBounds { west, south, east, north });
    let constraints = CameraConstraints { min_zoom, max_zoom, min_pitch, max_pitch, bounds };
    // SAFETY: live map handle.
    unsafe { map(handle) }.map.set_constraints(constraints);
}

/// `mapSetGestures(map, flags)`: bits pan 1, zoom 2, rotate 4, pitch 8, double-tap zoom 16, two-finger-tap zoom 32,
/// one-finger zoom 64.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapSetGestures(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
    flags: jint,
) {
    // SAFETY: live map handle.
    let map = &unsafe { map(handle) }.map;
    let mut config = map.gestures();
    let on = |bit: i32| flags & bit != 0;
    let e = &mut config.enabled;
    (e.pan, e.zoom, e.rotate, e.pitch) = (on(1), on(2), on(4), on(8));
    (e.double_tap_zoom, e.two_finger_tap_zoom, e.quick_zoom) = (on(16), on(32), on(64));
    map.set_gestures(config);
}

/// `mapProject(map, lng, lat, out)`: the point on screen in dp into `out[0..2]`; false behind the camera.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapProject<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    lng: jdouble,
    lat: jdouble,
    out: JDoubleArray<'caller>,
) -> jboolean {
    env.with_env(|env| -> jni::errors::Result<bool> {
        // SAFETY: live map handle.
        let Some(p) = unsafe { map(handle) }.map.project(LngLat::new(lng, lat)) else { return Ok(false) };
        out.set_region(env, 0, &[p.x, p.y])?;
        Ok(true)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapUnproject(map, x, y, out)`: the point on the map at `x`, `y` dp into `out[0..2]` (lng, lat); false above the
/// horizon.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapUnproject<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    x: jdouble,
    y: jdouble,
    out: JDoubleArray<'caller>,
) -> jboolean {
    env.with_env(|env| -> jni::errors::Result<bool> {
        // SAFETY: live map handle.
        let Some(p) = unsafe { map(handle) }.map.unproject(DVec2::new(x, y)) else { return Ok(false) };
        out.set_region(env, 0, &[p.lng, p.lat])?;
        Ok(true)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapVisibleBounds(map, out)`: west, south, east, north into `out[0..4]`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapVisibleBounds<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    out: JDoubleArray<'caller>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        // SAFETY: live map handle.
        let b = unsafe { map(handle) }.map.visible_bounds();
        out.set_region(env, 0, &[b.west, b.south, b.east, b.north])
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// Marker flag bits, as `LevelMarkers.kt` packs them.
const ROTATE_WITH_MAP: i32 = 1;
const VISIBLE: i32 = 2;
const BLOCKS_LABELS: i32 = 4;
const COLLIDES: i32 = 8;
const CLICKABLE: i32 = 16;

/// A marker from its JNI form: `kind` 0 icon (`icon` names it), 1 view; `floats` = icon scale, tint r g b a, view
/// width and height, anchor x y, offset x y, rotation, opacity, collision priority; `ints` = z-index, flags.
fn marker(
    env: &mut jni::Env<'_>,
    kind: jint,
    lng: f64,
    lat: f64,
    icon: &JString<'_>,
    floats: &JFloatArray<'_>,
    ints: &JIntArray<'_>,
) -> jni::errors::Result<Option<Marker>> {
    let mut f = [0.0f32; 14];
    floats.get_region(env, 0, &mut f)?;
    let mut i = [0i32; 2];
    ints.get_region(env, 0, &mut i)?;
    let content = match kind {
        0 if icon.is_null() => return Ok(None),
        0 => {
            MarkerContent::Icon { name: icon.try_to_string(env)?.into(), scale: f[0], color: [f[1], f[2], f[3], f[4]] }
        }
        _ => MarkerContent::view(f[5], f[6]),
    };
    let flags = i[1];
    Ok(Some(Marker {
        position: LngLat::new(lng, lat),
        content,
        anchor: [f[7], f[8]],
        offset: [f[9], f[10]],
        rotation: f[11],
        rotate_with_map: flags & ROTATE_WITH_MAP != 0,
        z_index: i[0],
        opacity: f[12],
        visible: flags & VISIBLE != 0,
        blocks_labels: flags & BLOCKS_LABELS != 0,
        collision: (flags & COLLIDES != 0).then_some(f[13]),
        clickable: flags & CLICKABLE != 0,
    }))
}

/// `mapAddMarker(map, kind, lng, lat, icon, floats, ints)` (see `marker`): the marker's id, or 0 for an icon marker
/// without an icon.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapAddMarker<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    kind: jint,
    lng: jdouble,
    lat: jdouble,
    icon: JString<'caller>,
    floats: JFloatArray<'caller>,
    ints: JIntArray<'caller>,
) -> jlong {
    env.with_env(|env| -> jni::errors::Result<jlong> {
        let Some(marker) = marker(env, kind, lng, lat, &icon, &floats, &ints)? else { return Ok(0) };
        // SAFETY: live map handle.
        Ok(unsafe { map(handle) }.map.add_marker(marker).0 as jlong)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapUpdateMarker(map, id, kind, lng, lat, icon, floats, ints)`: false if there's no such marker.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapUpdateMarker<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    id: jlong,
    kind: jint,
    lng: jdouble,
    lat: jdouble,
    icon: JString<'caller>,
    floats: JFloatArray<'caller>,
    ints: JIntArray<'caller>,
) -> jboolean {
    env.with_env(|env| -> jni::errors::Result<bool> {
        let Some(marker) = marker(env, kind, lng, lat, &icon, &floats, &ints)? else { return Ok(false) };
        // SAFETY: live map handle.
        Ok(unsafe { map(handle) }.map.update_marker(MarkerId(id as u64), marker))
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapRemoveMarker(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
    id: jlong,
) -> jboolean {
    // SAFETY: live map handle.
    unsafe { map(handle) }.map.remove_marker(MarkerId(id as u64))
}

/// `mapMarkerLayout(map, frameTimeNanos, ids, values)`: where the view markers are in the frame at `frameTimeNanos`
/// (Choreographer's frame time), bottom first: ids into `ids`, and x, y (dp), rotation (degrees), opacity into `values`,
/// as far as they have room. Returns how many view markers there are.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapMarkerLayout<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    frame_time_ns: jlong,
    ids: JLongArray<'caller>,
    values: JFloatArray<'caller>,
) -> jint {
    env.with_env(|env| -> jni::errors::Result<jint> {
        let mut places = Vec::new();
        // SAFETY: live map handle.
        unsafe { map(handle) }.map.marker_layout(frame_time_ns.max(0) as u64, &mut places);
        let room = ids.len(env)?.min(values.len(env)? / 4).min(places.len());
        let id_buf: Vec<i64> = places[..room].iter().map(|p| p.id.0 as i64).collect();
        let value_buf: Vec<f32> = places[..room].iter().flat_map(|p| [p.x, p.y, p.rotation, p.opacity]).collect();
        ids.set_region(env, 0, &id_buf)?;
        values.set_region(env, 0, &value_buf)?;
        Ok(places.len() as jint)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}
