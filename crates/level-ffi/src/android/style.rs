//! JNI for runtime style editing and GeoJSON data (`docs/STYLE.md` §13), mirroring `capi/style.rs`. Each edit is
//! checked at once on the calling (UI) thread and returns null, or why it was refused (the style is then unchanged).

use jni::EnvUnowned;
use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{JByteArray, JClass, JString};
use jni::sys::jlong;
use level::{GeoJson, StyleChange, StyleError};

use super::{error_string, map};

/// A Java string that may be null.
fn optional(env: &jni::Env<'_>, text: &JString<'_>) -> jni::errors::Result<Option<String>> {
    if text.is_null() { Ok(None) } else { text.try_to_string(env).map(Some) }
}

/// Null for a valid edit, else the message.
fn edited<'caller>(
    env: &mut jni::Env<'caller>,
    result: Result<StyleChange, StyleError>,
) -> jni::errors::Result<JString<'caller>> {
    error_string(env, result.map(|_| ()))
}

/// `mapAddLayer(map, json, before)`: a layer from JSONC, below the layer `before` (null: on top).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapAddLayer<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    json: JString<'caller>,
    before: JString<'caller>,
) -> JString<'caller> {
    env.with_env(|env| -> jni::errors::Result<JString<'caller>> {
        let json = json.try_to_string(env)?;
        let before = optional(env, &before)?;
        // SAFETY: live map handle.
        let result = unsafe { map(handle) }.map.add_layer_json(&json, before.as_deref());
        edited(env, result)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapRemoveLayer(map, id)`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapRemoveLayer<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    id: JString<'caller>,
) -> JString<'caller> {
    env.with_env(|env| -> jni::errors::Result<JString<'caller>> {
        let id = id.try_to_string(env)?;
        // SAFETY: live map handle.
        let result = unsafe { map(handle) }.map.remove_layer(&id);
        edited(env, result)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapSetLayerProperty(map, layer, name, valueJson)`: the value as JSON text; `null` resets it to its default.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapSetLayerProperty<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    layer: JString<'caller>,
    name: JString<'caller>,
    value_json: JString<'caller>,
) -> JString<'caller> {
    env.with_env(|env| -> jni::errors::Result<JString<'caller>> {
        let (layer, name) = (layer.try_to_string(env)?, name.try_to_string(env)?);
        let value = match optional(env, &value_json)? {
            Some(text) => match serde_json::from_str(&text) {
                Ok(value) => value,
                Err(e) => return env.new_string(format!("the value isn't JSON ({e}): {text}")),
            },
            None => serde_json::Value::Null,
        };
        // SAFETY: live map handle.
        let result = unsafe { map(handle) }.map.set_layer_property(&layer, &name, value);
        edited(env, result)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapSetFilter(map, layer, filter)`: expression text; null or empty removes the filter.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapSetFilter<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    layer: JString<'caller>,
    filter: JString<'caller>,
) -> JString<'caller> {
    env.with_env(|env| -> jni::errors::Result<JString<'caller>> {
        let layer = layer.try_to_string(env)?;
        let filter = optional(env, &filter)?;
        // SAFETY: live map handle.
        let result = unsafe { map(handle) }.map.set_filter(&layer, filter.as_deref().unwrap_or_default());
        edited(env, result)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapAddSource(map, id, json)`: a source from JSONC. It loads nothing until a layer draws it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapAddSource<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    id: JString<'caller>,
    json: JString<'caller>,
) -> JString<'caller> {
    env.with_env(|env| -> jni::errors::Result<JString<'caller>> {
        let (id, json) = (id.try_to_string(env)?, json.try_to_string(env)?);
        // SAFETY: live map handle.
        let result = unsafe { map(handle) }.map.add_source_json(&id, &json);
        edited(env, result)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapRemoveSource(map, id)`: layers that draw it must go first.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapRemoveSource<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    id: JString<'caller>,
) -> JString<'caller> {
    env.with_env(|env| -> jni::errors::Result<JString<'caller>> {
        let id = id.try_to_string(env)?;
        // SAFETY: live map handle.
        let result = unsafe { map(handle) }.map.remove_source(&id);
        edited(env, result)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapSetGeoJson(map, source, data)`: GeoJSON text as UTF-8, parsed on a worker. Bad data, or a source the style
/// doesn't have, comes back as a `source_error` event.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapSetGeoJson<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    source: JString<'caller>,
    data: JByteArray<'caller>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let source = source.try_to_string(env)?;
        let data = env.convert_byte_array(&data)?;
        // SAFETY: live map handle.
        unsafe { map(handle) }.map.set_geojson(&source, GeoJson::Bytes(data));
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>();
}

/// `mapAttributions(map)`: the attributions of the sources the map draws, a JSON array of strings (see
/// `lvl_map_attributions`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapAttributions<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
) -> JString<'caller> {
    env.with_env(|env| -> jni::errors::Result<JString<'caller>> {
        // SAFETY: live map handle.
        let attributions = unsafe { map(handle) }.map.attributions();
        env.new_string(serde_json::Value::from(attributions).to_string())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}
