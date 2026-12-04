//! The location puck (`docs/PLAN.md` §4.8, §4.13): where the user is, and how the puck looks. The engine draws it
//! above every label and below the markers, and glides it from one location to the next.

use std::ffi::c_char;

use level::{LngLat, Location, PuckStyle};

use super::{LvlMap, guard, string};

/// Where the user is. Start from `lvl_location`, which fills in the defaults.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LvlLocation {
    /// Degrees. A position that isn't finite hides the puck.
    pub lng: f64,
    pub lat: f64,
    /// How far off the position may be, in metres: the radius of the accuracy circle. NaN, 0 or less: no circle.
    pub accuracy: f64,
    /// Degrees clockwise from true north that the user faces or moves. NaN: no heading.
    pub heading: f64,
    /// The puck glides here over 500 ms from where it is shown, the heading turning the short way round. The first
    /// location, and one that isn't animated, show at once.
    pub animated: bool,
}

impl From<LvlLocation> for Location {
    fn from(l: LvlLocation) -> Self {
        Location {
            position: LngLat::new(l.lng, l.lat),
            accuracy: Some(l.accuracy),
            heading: Some(l.heading),
            animated: l.animated,
        }
    }
}

impl From<Location> for LvlLocation {
    fn from(l: Location) -> Self {
        Self {
            lng: l.position.lng,
            lat: l.position.lat,
            accuracy: l.accuracy.unwrap_or(f64::NAN),
            heading: l.heading.unwrap_or(f64::NAN),
            animated: l.animated,
        }
    }
}

/// A location at `lng`, `lat` without accuracy or heading, gliding there.
#[unsafe(no_mangle)]
pub extern "C" fn lvl_location(lng: f64, lat: f64) -> LvlLocation {
    Location::new(LngLat::new(lng, lat)).into()
}

/// Shows the location puck at `location`, or hides it (null). The puck isn't drawn until the map has a style.
///
/// # Safety
/// `map` must be a live map; `location` null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_set_location(map: *const LvlMap, location: *const LvlLocation) {
    guard((), || {
        // SAFETY: guaranteed by the caller.
        let location = unsafe { location.as_ref() }.map(|l| (*l).into());
        // SAFETY: guaranteed by the caller.
        unsafe { &*map }.map.set_location(location);
    });
}

/// The location as last set (not where the puck is during a glide), into `out`: no accuracy or heading as NaN. False
/// (and `out` left alone) while the puck is hidden or if `out` is null.
///
/// # Safety
/// `map` must be a live map; `out` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_location(map: *const LvlMap, out: *mut LvlLocation) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let Some(out) = (unsafe { out.as_mut() }) else { return false };
        // SAFETY: guaranteed by the caller.
        let Some(location) = unsafe { &*map }.map.location() else { return false };
        *out = location.into();
        true
    })
}

/// How the location puck looks. Colours are sRGB 0–1 with straight alpha; sizes are points. Start from
/// `lvl_puck_style`, Level's own puck (a blue dot).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LvlPuckStyle {
    /// The dot's colour; it also tints an SDF `dot_icon`.
    pub dot_color: [f32; 4],
    /// The dot's radius, inside the ring.
    pub dot_radius: f32,
    /// The ring around the dot, and how wide it is outside the dot's radius.
    pub ring_color: [f32; 4],
    pub ring_width: f32,
    /// A soft glow (or shadow) around the ring, and about how far past the ring it reaches (the ring's disc blurred by
    /// a Gaussian of σ = half the width).
    pub halo_color: [f32; 4],
    pub halo_width: f32,
    /// The accuracy circle's fill, and the line along its edge (centred on it) with its width.
    pub accuracy_fill: [f32; 4],
    pub accuracy_stroke: [f32; 4],
    pub accuracy_stroke_width: f32,
    /// The heading cone's colour at the dot (it fades out towards its end; it also tints an SDF `heading_icon`), how
    /// far it reaches from the location, and how wide it is in degrees.
    pub heading_color: [f32; 4],
    pub heading_length: f32,
    pub heading_spread: f32,
    /// The name (UTF-8) of an icon registered with the engine to draw in place of the dot, ring and halo, upright and
    /// centred on the location; null for Level's dot. Until an icon of that name is registered, nothing is drawn there.
    pub dot_icon: *const c_char,
    /// The name of an icon to draw in place of the heading cone, centred on the location with its top along the
    /// heading; null for Level's cone. Until an icon of that name is registered, nothing is drawn there.
    pub heading_icon: *const c_char,
}

/// Level's own puck: a 6 pt blue dot in a 2.5 pt white ring with a soft shadow, a translucent blue accuracy circle and
/// a blue heading cone 48 pt long and 60° wide, without icons.
#[unsafe(no_mangle)]
pub extern "C" fn lvl_puck_style() -> LvlPuckStyle {
    let s = PuckStyle::default();
    LvlPuckStyle {
        dot_color: s.dot_color,
        dot_radius: s.dot_radius,
        ring_color: s.ring_color,
        ring_width: s.ring_width,
        halo_color: s.halo_color,
        halo_width: s.halo_width,
        accuracy_fill: s.accuracy_fill,
        accuracy_stroke: s.accuracy_stroke,
        accuracy_stroke_width: s.accuracy_stroke_width,
        heading_color: s.heading_color,
        heading_length: s.heading_length,
        heading_spread: s.heading_spread,
        dot_icon: std::ptr::null(),
        heading_icon: std::ptr::null(),
    }
}

/// Sets how the location puck looks (null: Level's own puck). The icon names are copied.
///
/// # Safety
/// `map` must be a live map; `style` null or valid, its icon names null or valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_set_puck_style(map: *const LvlMap, style: *const LvlPuckStyle) {
    guard((), || {
        // SAFETY: guaranteed by the caller.
        let style = match unsafe { style.as_ref() } {
            None => PuckStyle::default(),
            Some(s) => PuckStyle {
                dot_color: s.dot_color,
                dot_radius: s.dot_radius,
                ring_color: s.ring_color,
                ring_width: s.ring_width,
                halo_color: s.halo_color,
                halo_width: s.halo_width,
                accuracy_fill: s.accuracy_fill,
                accuracy_stroke: s.accuracy_stroke,
                accuracy_stroke_width: s.accuracy_stroke_width,
                heading_color: s.heading_color,
                heading_length: s.heading_length,
                heading_spread: s.heading_spread,
                // SAFETY: guaranteed by the caller.
                dot_icon: unsafe { string(s.dot_icon) }.map(Into::into),
                // SAFETY: guaranteed by the caller.
                heading_icon: unsafe { string(s.heading_icon) }.map(Into::into),
            },
        };
        // SAFETY: guaranteed by the caller.
        unsafe { &*map }.map.set_puck_style(style);
    });
}
