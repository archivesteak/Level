//! Markers (`docs/PLAN.md` §4.13): icon markers the engine draws, and view markers the app draws itself and places
//! each frame where `lvl_map_marker_layout` says.

use std::ffi::c_char;

use level::{LngLat, Marker, MarkerContent, MarkerId, MarkerPlace};

use super::{LvlMap, guard, string};

/// What a marker shows.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LvlMarkerKind {
    /// An icon the engine draws (`icon`, `icon_scale`, `icon_color`).
    Icon = 0,
    /// A view the app draws (`view_width` × `view_height` points); the engine places it.
    View = 1,
}

/// A marker. Start from `lvl_marker_icon` or `lvl_marker_view`, which fill in the defaults.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LvlMarker {
    /// Where it is, degrees.
    pub lng: f64,
    pub lat: f64,
    pub kind: LvlMarkerKind,
    /// Icon markers: the icon's name (UTF-8), as registered with `lvl_engine_add_icon` and friends. Until an icon of
    /// that name is registered the marker isn't drawn.
    pub icon: *const c_char,
    /// Icon markers: multiplies the icon's own size.
    pub icon_scale: f32,
    /// Icon markers: tints an SDF icon (sRGB 0–1, straight alpha); colour icons show as they are.
    pub icon_color: [f32; 4],
    /// View markers: the view's size, points.
    pub view_width: f32,
    pub view_height: f32,
    /// Which point of the content sits on the position, as fractions of its size from the top-left (0.5, 1 is the
    /// bottom centre, a pin's tip).
    pub anchor_x: f32,
    pub anchor_y: f32,
    /// Points added on screen after anchoring, y down.
    pub offset_x: f32,
    pub offset_y: f32,
    /// Degrees clockwise, around the position: from the top of the screen, or from north with `rotate_with_map`.
    pub rotation: f32,
    pub rotate_with_map: bool,
    /// Drawing order among markers: higher on top; equal ones in the order added.
    pub z_index: i32,
    /// 0–1.
    pub opacity: f32,
    pub visible: bool,
    /// Labels keep clear of it.
    pub blocks_labels: bool,
    /// Hides where it would overlap a colliding marker of higher `collision_priority` (then higher `z_index`, then
    /// older). A colliding marker always blocks labels.
    pub collides: bool,
    pub collision_priority: f32,
    /// Taps on it are `marker_click` events (icon markers; views take their own touches).
    pub clickable: bool,
}

/// Where a marker is: for a frame (`lvl_map_marker_layout`), or now (`lvl_map_marker_place`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LvlMarkerPlace {
    /// The marker, from `lvl_map_add_marker`.
    pub id: u64,
    /// The content's top-left corner, points from the map's top-left, before rotation.
    pub x: f32,
    pub y: f32,
    /// The content's size, points.
    pub width: f32,
    pub height: f32,
    /// Degrees clockwise on screen, around the marker's position.
    pub rotation: f32,
    /// 0–1: the marker's opacity, times its fade when collisions hide it; 0 when hidden or behind the camera.
    pub opacity: f32,
}

impl From<MarkerPlace> for LvlMarkerPlace {
    fn from(p: MarkerPlace) -> Self {
        Self { id: p.id.0, x: p.x, y: p.y, width: p.width, height: p.height, rotation: p.rotation, opacity: p.opacity }
    }
}

fn from_marker(marker: &Marker, kind: LvlMarkerKind) -> LvlMarker {
    let (view_width, view_height) = match marker.content {
        MarkerContent::View { size } => (size[0], size[1]),
        MarkerContent::Icon { .. } => (0.0, 0.0),
    };
    LvlMarker {
        lng: marker.position.lng,
        lat: marker.position.lat,
        kind,
        icon: std::ptr::null(),
        icon_scale: 1.0,
        icon_color: [0.0, 0.0, 0.0, 1.0],
        view_width,
        view_height,
        anchor_x: marker.anchor[0],
        anchor_y: marker.anchor[1],
        offset_x: marker.offset[0],
        offset_y: marker.offset[1],
        rotation: marker.rotation,
        rotate_with_map: marker.rotate_with_map,
        z_index: marker.z_index,
        opacity: marker.opacity,
        visible: marker.visible,
        blocks_labels: marker.blocks_labels,
        collides: marker.collision.is_some(),
        collision_priority: marker.collision.unwrap_or(0.0),
        clickable: marker.clickable,
    }
}

/// An icon marker at `lng`, `lat` showing `icon` (the pointer is kept, not copied: it must stay valid while the struct
/// is used), centred, at its own size, visible, clickable, blocking labels, without collisions.
#[unsafe(no_mangle)]
pub extern "C" fn lvl_marker_icon(lng: f64, lat: f64, icon: *const c_char) -> LvlMarker {
    let marker = Marker::new(LngLat::new(lng, lat), MarkerContent::icon(""));
    LvlMarker { icon, ..from_marker(&marker, LvlMarkerKind::Icon) }
}

/// A view marker at `lng`, `lat` for a view of `width` × `height` points, with the same defaults as `lvl_marker_icon`.
#[unsafe(no_mangle)]
pub extern "C" fn lvl_marker_view(lng: f64, lat: f64, width: f32, height: f32) -> LvlMarker {
    let marker = Marker::new(LngLat::new(lng, lat), MarkerContent::view(width, height));
    from_marker(&marker, LvlMarkerKind::View)
}

/// The marker `m` describes; `None` for an icon marker without an icon name.
///
/// # Safety
/// `m.icon` must be null or a valid NUL-terminated string.
unsafe fn to_marker(m: &LvlMarker) -> Option<Marker> {
    let content = match m.kind {
        LvlMarkerKind::Icon => MarkerContent::Icon {
            // SAFETY: guaranteed by the caller.
            name: unsafe { string(m.icon) }?.into(),
            scale: m.icon_scale,
            color: m.icon_color,
        },
        LvlMarkerKind::View => MarkerContent::view(m.view_width, m.view_height),
    };
    Some(Marker {
        position: LngLat::new(m.lng, m.lat),
        content,
        anchor: [m.anchor_x, m.anchor_y],
        offset: [m.offset_x, m.offset_y],
        rotation: m.rotation,
        rotate_with_map: m.rotate_with_map,
        z_index: m.z_index,
        opacity: m.opacity,
        visible: m.visible,
        blocks_labels: m.blocks_labels,
        collision: m.collides.then_some(m.collision_priority),
        clickable: m.clickable,
    })
}

/// Adds a marker and returns its id (never 0), or 0 if `marker` is null or an icon marker has no icon name.
///
/// # Safety
/// `map` must be a live map; `marker` null or valid, its `icon` null or a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_add_marker(map: *const LvlMap, marker: *const LvlMarker) -> u64 {
    guard(0, || {
        // SAFETY: guaranteed by the caller.
        let Some(marker) = (unsafe { marker.as_ref() }).and_then(|m| unsafe { to_marker(m) }) else { return 0 };
        // SAFETY: guaranteed by the caller.
        unsafe { &*map }.map.add_marker(marker).0
    })
}

/// Replaces marker `id` (to move, restyle, show or hide it). Returns false if there's no such marker, `marker` is null
/// or an icon marker has no icon name.
///
/// # Safety
/// `map` must be a live map; `marker` null or valid, its `icon` null or a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_update_marker(map: *const LvlMap, id: u64, marker: *const LvlMarker) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let Some(marker) = (unsafe { marker.as_ref() }).and_then(|m| unsafe { to_marker(m) }) else { return false };
        // SAFETY: guaranteed by the caller.
        unsafe { &*map }.map.update_marker(MarkerId(id), marker)
    })
}

/// Removes marker `id`. Returns false if there was no such marker.
///
/// # Safety
/// `map` must be a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_remove_marker(map: *const LvlMap, id: u64) -> bool {
    // SAFETY: guaranteed by the caller.
    guard(false, || unsafe { &*map }.map.remove_marker(MarkerId(id)))
}

/// Where the view markers are in the frame shown at `frame_time_ns` (the display link's timestamp for the frame,
/// `CADisplayLink.targetTimestamp` or Choreographer's frame time, on `lvl_clock_now_ns`'s clock): the same camera the
/// map draws that frame with. Call it as you lay out each frame and move your views there. Writes up to `capacity`
/// places to `out`, bottom first, and returns how many view markers there are (call again with more room if that's
/// more than `capacity`).
///
/// # Safety
/// `map` must be a live map; `out` null (with `capacity` 0) or writable for `capacity` places.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_marker_layout(
    map: *const LvlMap,
    frame_time_ns: u64,
    out: *mut LvlMarkerPlace,
    capacity: usize,
) -> usize {
    guard(0, || {
        let mut places = Vec::new();
        // SAFETY: guaranteed by the caller.
        unsafe { &*map }.map.marker_layout(frame_time_ns, &mut places);
        if !out.is_null() {
            // SAFETY: guaranteed by the caller.
            let out = unsafe { std::slice::from_raw_parts_mut(out, capacity) };
            for (slot, place) in out.iter_mut().zip(&places) {
                *slot = (*place).into();
            }
        }
        places.len()
    })
}

/// The markers shown at `x`, `y` points now, topmost first: where a touch there lands (views above icon markers, then
/// by `z_index`, then newest). Hidden markers, those faded out by collisions and icon markers without their icon aren't
/// there. Writes up to `capacity` ids to `out` and returns how many markers there are.
///
/// # Safety
/// `map` must be a live map; `out` null (with `capacity` 0) or writable for `capacity` ids.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_markers_at(
    map: *const LvlMap,
    x: f64,
    y: f64,
    out: *mut u64,
    capacity: usize,
) -> usize {
    guard(0, || {
        // SAFETY: guaranteed by the caller.
        let found = unsafe { &*map }.map.markers_at(level::DVec2::new(x, y));
        if !out.is_null() {
            // SAFETY: guaranteed by the caller.
            let out = unsafe { std::slice::from_raw_parts_mut(out, capacity) };
            for (slot, id) in out.iter_mut().zip(&found) {
                *slot = id.0;
            }
        }
        found.len()
    })
}

/// The point `x`, `y` (points on the map) in marker `id`'s content now: points from the content's top-left, in its
/// own unrotated frame, into `out[0..2]` (where a touch lands in the view the marker shows). False if the marker isn't
/// shown.
///
/// # Safety
/// `map` must be a live map; `out` writable for 2 floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_marker_point(map: *const LvlMap, id: u64, x: f64, y: f64, out: *mut f32) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let Some(p) = unsafe { &*map }.map.marker_point(MarkerId(id), level::DVec2::new(x, y)) else { return false };
        // SAFETY: guaranteed by the caller.
        unsafe { std::slice::from_raw_parts_mut(out, 2) }.copy_from_slice(&[p.x as f32, p.y as f32]);
        true
    })
}

/// Where marker `id` is now, into `out`. False if it isn't shown.
///
/// # Safety
/// `map` must be a live map; `out` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_marker_place(map: *const LvlMap, id: u64, out: *mut LvlMarkerPlace) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let Some(place) = unsafe { &*map }.map.marker_place(MarkerId(id)) else { return false };
        // SAFETY: guaranteed by the caller.
        unsafe { *out = place.into() };
        true
    })
}
