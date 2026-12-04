//! JNI for the location puck (`docs/PLAN.md` §4.8, §4.13), mirroring `capi/location.rs`. Everything applies at once on
//! the calling (UI) thread.

use jni::EnvUnowned;
use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{JClass, JFloatArray, JString};
use jni::sys::{jboolean, jdouble, jlong};
use level::{LngLat, Location, PuckStyle};

use super::map;

/// `mapSetLocation(map, lng, lat, accuracy, heading, animated)`: shows the puck there. An accuracy (metres) that is
/// NaN, 0 or less draws no circle; a heading that is NaN draws none.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapSetLocation(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
    lng: jdouble,
    lat: jdouble,
    accuracy: jdouble,
    heading: jdouble,
    animated: jboolean,
) {
    let location =
        Location { position: LngLat::new(lng, lat), accuracy: Some(accuracy), heading: Some(heading), animated };
    // SAFETY: live map handle.
    unsafe { map(handle) }.map.set_location(Some(location));
}

/// `mapClearLocation(map)`: hides the puck.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapClearLocation(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
) {
    // SAFETY: live map handle.
    unsafe { map(handle) }.map.set_location(None);
}

/// How many floats `mapSetPuckStyle` takes.
const STYLE_FLOATS: usize = 30;

/// `mapSetPuckStyle(map, floats, dotIcon, headingIcon)`: `floats` = dot r g b a, dot radius, ring r g b a, ring width,
/// halo r g b a, halo width, accuracy fill r g b a, accuracy stroke r g b a, stroke width, heading r g b a, heading
/// length, heading spread (colours sRGB 0–1 with straight alpha, sizes dp); the icon names are null for Level's own dot
/// and cone.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapSetPuckStyle<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    floats: JFloatArray<'caller>,
    dot_icon: JString<'caller>,
    heading_icon: JString<'caller>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let mut f = [0.0f32; STYLE_FLOATS];
        floats.get_region(env, 0, &mut f)?;
        let color = |at: usize| [f[at], f[at + 1], f[at + 2], f[at + 3]];
        let name = |env: &mut jni::Env<'_>, s: &JString<'_>| -> jni::errors::Result<_> {
            Ok(if s.is_null() { None } else { Some(s.try_to_string(env)?.into()) })
        };
        let style = PuckStyle {
            dot_color: color(0),
            dot_radius: f[4],
            ring_color: color(5),
            ring_width: f[9],
            halo_color: color(10),
            halo_width: f[14],
            accuracy_fill: color(15),
            accuracy_stroke: color(19),
            accuracy_stroke_width: f[23],
            heading_color: color(24),
            heading_length: f[28],
            heading_spread: f[29],
            dot_icon: name(env, &dot_icon)?,
            heading_icon: name(env, &heading_icon)?,
        };
        // SAFETY: live map handle.
        unsafe { map(handle) }.map.set_puck_style(style);
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}
