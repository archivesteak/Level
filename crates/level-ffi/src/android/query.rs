//! JNI for rendered-feature queries, mirroring `capi/query.rs`.

use jni::EnvUnowned;
use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{JClass, JObjectArray, JString};
use jni::sys::{jdouble, jlong};
use level::{DVec2, QueryRegion};

use super::map;

/// `mapQueryPoint(map, x, y, radius, layers)`: the features drawn within `radius` dp of `x`, `y` now, as
/// `lvl_map_query_point`'s JSON; `layers` null searches every layer. Blocks for at most about a frame.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapQueryPoint<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    x: jdouble,
    y: jdouble,
    radius: jdouble,
    layers: JObjectArray<'caller, JString<'caller>>,
) -> JString<'caller> {
    env.with_env(|env| {
        let region = QueryRegion::Point { position: DVec2::new(x, y), radius: radius.max(0.0) };
        query(env, handle, region, &layers)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapQueryBox(map, x0, y0, x1, y1, layers)`: the features drawn in the box with those corners (dp) now, as
/// `mapQueryPoint` gives them.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapQueryBox<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    x0: jdouble,
    y0: jdouble,
    x1: jdouble,
    y1: jdouble,
    layers: JObjectArray<'caller, JString<'caller>>,
) -> JString<'caller> {
    env.with_env(|env| {
        let (a, b) = (DVec2::new(x0, y0), DVec2::new(x1, y1));
        query(env, handle, QueryRegion::Box { min: a.min(b), max: a.max(b) }, &layers)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

fn query<'caller>(
    env: &mut jni::Env<'caller>,
    handle: jlong,
    region: QueryRegion,
    layers: &JObjectArray<'_, JString<'_>>,
) -> jni::errors::Result<JString<'caller>> {
    let layers = if layers.is_null() {
        None
    } else {
        let count = layers.len(env)?;
        let mut ids = Vec::with_capacity(count);
        for i in 0..count {
            ids.push(layers.get_element(env, i)?.try_to_string(env)?);
        }
        Some(ids)
    };
    let layers: Option<Vec<&str>> = layers.as_ref().map(|ids| ids.iter().map(String::as_str).collect());
    // SAFETY: live map handle.
    let found = unsafe { map(handle) }.map.query_rendered_features(region, layers.as_deref());
    env.new_string(crate::json::features(&found))
}
