//! Feature state (`docs/STYLE.md` §12): small per-feature values the app sets at runtime, such as `selected` or
//! `hover`, that paint reads as `state.key`. A change shows at once, fading over the layer's transition, and rebuilds
//! no tiles.
//!
//! Features are named by their source's id and their own id as JSON text: a vector tile feature's number (`42`), or a
//! GeoJSON feature's `id` (or `promote_id` property), such as `"cafe-17"`. State lasts until it's removed, the source
//! is removed or the style is replaced, and applies to tiles that load later too.
//!
//! A call that fails returns false and changes nothing. If `error` isn't null, `*error` gets why (free it with
//! `lvl_string_free`); on success it's set to null.

use std::ffi::c_char;
use std::ptr::null_mut;

use super::{LvlMap, c_string, guard, report, string};
use crate::json::{feature_id, state_object};

/// Merges `state_json` (UTF-8 JSON: an object) into the state of feature `id_json` of source `source`. A `null`
/// value removes its key.
///
/// # Safety
/// `map` must be a live map; `source`, `id_json` and `state_json` null (an error) or valid NUL-terminated strings;
/// `error` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_set_feature_state(
    map: *const LvlMap,
    source: *const c_char,
    id_json: *const c_char,
    state_json: *const c_char,
    error: *mut *mut c_char,
) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let (source, id, state) = unsafe { (string(source), string(id_json), string(state_json)) };
        let result = (|| {
            let (source, id, state) = (source.ok_or("no source (null)")?, id.ok_or("no feature id (null)")?, state);
            let (id, state) = (feature_id(&id)?, state_object(&state.ok_or("no state (null)")?)?);
            // SAFETY: guaranteed by the caller.
            unsafe { &*map }.map.set_feature_state(&source, &id, &state);
            Ok::<(), String>(())
        })();
        // SAFETY: guaranteed by the caller.
        unsafe { report(result, error) }
    })
}

/// Removes the key `key` from the state of feature `id_json` of source `source`, or all of its state when `key` is
/// null.
///
/// # Safety
/// `map` must be a live map; `source` and `id_json` null (an error) or valid NUL-terminated strings; `key` null or
/// one; `error` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_remove_feature_state(
    map: *const LvlMap,
    source: *const c_char,
    id_json: *const c_char,
    key: *const c_char,
    error: *mut *mut c_char,
) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let (source, id, key) = unsafe { (string(source), string(id_json), string(key)) };
        let result = (|| {
            let (source, id) = (source.ok_or("no source (null)")?, feature_id(&id.ok_or("no feature id (null)")?)?);
            // SAFETY: guaranteed by the caller.
            unsafe { &*map }.map.remove_feature_state(&source, &id, key.as_deref());
            Ok::<(), String>(())
        })();
        // SAFETY: guaranteed by the caller.
        unsafe { report(result, error) }
    })
}

/// The state of feature `id_json` of source `source` as set so far: a JSON object, `{}` when it has none. Free it with
/// `lvl_string_free`. Null when `source` or `id_json` is null or the id isn't a number or a string.
///
/// # Safety
/// `map` must be a live map; `source` and `id_json` null or valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_feature_state(
    map: *const LvlMap,
    source: *const c_char,
    id_json: *const c_char,
) -> *mut c_char {
    guard(null_mut(), || {
        // SAFETY: guaranteed by the caller.
        let (Some(source), Some(id)) = (unsafe { string(source) }, unsafe { string(id_json) }) else {
            return null_mut();
        };
        let Ok(id) = feature_id(&id) else { return null_mut() };
        // SAFETY: guaranteed by the caller.
        let state = unsafe { &*map }.map.feature_state(&source, &id);
        c_string(&serde_json::Value::Object(state).to_string())
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::CStr;
    use std::ptr::null;

    use super::*;
    use crate::capi::{
        LvlBackend, LvlEngineConfig, LvlHost, lvl_engine_free, lvl_engine_new, lvl_map_free, lvl_map_new,
        lvl_string_free,
    };

    /// A string from Level, freed.
    ///
    /// # Safety
    /// `s` must be a string from Level.
    unsafe fn text(s: *mut c_char) -> String {
        assert!(!s.is_null(), "a string was expected");
        // SAFETY: guaranteed by the caller.
        let out = unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned();
        // SAFETY: as above; freed once.
        unsafe { lvl_string_free(s) };
        out
    }

    /// States are merged, read back and removed; bad ids and states are errors. No GPU surface needed.
    #[test]
    fn states_are_merged_read_back_and_checked() {
        let host =
            LvlHost { ctx: null_mut(), fetch: None, cancel: None, wake: None, request_vsync: None, release: None };
        let config = LvlEngineConfig { cache_dir: null(), cache_max_bytes: 0, backend: LvlBackend::Auto, host };
        // SAFETY: valid config; every handle below is live when used and freed once; strings are NUL-terminated.
        unsafe {
            let engine = lvl_engine_new(&config);
            let map = lvl_map_new(engine, null());
            let (source, id) = (c"places".as_ptr(), c"\"cafe\"".as_ptr());
            let mut error: *mut c_char = null_mut();
            assert!(lvl_map_set_feature_state(map, source, id, c"{\"a\": 1}".as_ptr(), &mut error));
            assert!(error.is_null());
            assert!(lvl_map_set_feature_state(map, source, id, c"{\"b\": true}".as_ptr(), null_mut()));
            assert_eq!(text(lvl_map_feature_state(map, source, id)), r#"{"a":1,"b":true}"#);
            assert!(lvl_map_remove_feature_state(map, source, id, c"a".as_ptr(), null_mut()));
            assert_eq!(text(lvl_map_feature_state(map, source, id)), r#"{"b":true}"#);
            assert!(lvl_map_remove_feature_state(map, source, id, null(), null_mut()));
            assert_eq!(text(lvl_map_feature_state(map, source, id)), "{}");
            // A number id is another feature.
            assert_eq!(text(lvl_map_feature_state(map, source, c"7".as_ptr())), "{}");

            assert!(!lvl_map_set_feature_state(map, source, c"[1]".as_ptr(), c"{}".as_ptr(), &mut error));
            assert!(text(error).contains("number or a string"));
            assert!(!lvl_map_set_feature_state(map, source, id, c"[]".as_ptr(), &mut error));
            assert!(text(error).contains("JSON object"));
            assert!(!lvl_map_set_feature_state(map, null(), id, c"{}".as_ptr(), &mut error));
            assert!(text(error).contains("no source"));
            assert!(lvl_map_feature_state(map, source, c"nope".as_ptr()).is_null());
            lvl_map_free(map);
            lvl_engine_free(engine);
        }
    }
}
