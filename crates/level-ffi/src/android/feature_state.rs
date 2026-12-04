//! JNI for feature state (`docs/STYLE.md` §12), mirroring `capi/feature_state.rs`: features are named by their source
//! and their id as JSON text (`42`, `"cafe"`), and states are JSON objects.

use jni::EnvUnowned;
use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{JClass, JString};
use jni::sys::jlong;

use super::{error_string, map};
use crate::json::{feature_id, state_object};

/// `mapSetFeatureState(map, source, idJson, stateJson)`: merges the state (a `null` value removes its key). Null, or
/// why the id or state was refused.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapSetFeatureState<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    source: JString<'caller>,
    id_json: JString<'caller>,
    state_json: JString<'caller>,
) -> JString<'caller> {
    env.with_env(|env| -> jni::errors::Result<JString<'caller>> {
        let (source, id, state) =
            (source.try_to_string(env)?, id_json.try_to_string(env)?, state_json.try_to_string(env)?);
        let result = feature_id(&id).and_then(|id| Ok((id, state_object(&state)?))).map(|(id, state)| {
            // SAFETY: live map handle.
            unsafe { map(handle) }.map.set_feature_state(&source, &id, &state);
        });
        error_string(env, result)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapRemoveFeatureState(map, source, idJson, key)`: removes `key` (null: all of the state). Null, or why the id was
/// refused.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapRemoveFeatureState<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    source: JString<'caller>,
    id_json: JString<'caller>,
    key: JString<'caller>,
) -> JString<'caller> {
    env.with_env(|env| -> jni::errors::Result<JString<'caller>> {
        let (source, id) = (source.try_to_string(env)?, id_json.try_to_string(env)?);
        let key = if key.is_null() { None } else { Some(key.try_to_string(env)?) };
        let result = feature_id(&id).map(|id| {
            // SAFETY: live map handle.
            unsafe { map(handle) }.map.remove_feature_state(&source, &id, key.as_deref());
        });
        error_string(env, result)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapFeatureState(map, source, idJson)`: the state as a JSON object (`{}` when it has none); null for a bad id.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapFeatureState<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    source: JString<'caller>,
    id_json: JString<'caller>,
) -> JString<'caller> {
    env.with_env(|env| -> jni::errors::Result<JString<'caller>> {
        let (source, id) = (source.try_to_string(env)?, id_json.try_to_string(env)?);
        let Ok(id) = feature_id(&id) else { return Ok(JString::null()) };
        // SAFETY: live map handle.
        let state = unsafe { map(handle) }.map.feature_state(&source, &id);
        env.new_string(serde_json::Value::Object(state).to_string())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}
