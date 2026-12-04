//! Runtime style editing (`docs/STYLE.md` §13) and GeoJSON data.
//!
//! Each edit is checked at once, exactly as the same content in a style document, against the map's style as the
//! calls so far left it. A map without a style starts from an empty one; `lvl_map_set_style_json` and
//! `lvl_map_set_style_builtin` drop every edit. The map then redoes as little as the edit needs: a paint value only
//! fades to its new value, and a layout change rebuilds that layer alone while the old version keeps drawing.
//!
//! An edit that fails returns false and leaves the style as it was. If `error` isn't null, `*error` gets every problem
//! found, with positions and hints (free it with `lvl_string_free`); on success it's set to null.

use std::ffi::c_char;

use level::{GeoJson, Map, StyleChange};

use super::{LvlMap, bytes, guard, report, string};

/// Makes `edit` to `map`'s style and reports its error through `error`. Returns whether it was valid.
///
/// # Safety
/// `map` must be a live map; `error` null or writable.
unsafe fn edit(
    map: *const LvlMap,
    error: *mut *mut c_char,
    f: impl FnOnce(&Map) -> Result<StyleChange, String>,
) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let result = f(&unsafe { &*map }.map).map(|_| ());
        // SAFETY: guaranteed by the caller.
        unsafe { report(result, error) }
    })
}

/// `text`, or an error naming `what` when it's null.
fn required(text: Option<String>, what: &str) -> Result<String, String> {
    text.ok_or_else(|| format!("no {what} (null)"))
}

/// Adds a layer from JSONC (UTF-8): one layer object, as in a style's `layers`. It goes below the layer `before`, or on
/// top when `before` is null. The tiles in view build it alone, and the rest of each tile stays as it is.
///
/// # Safety
/// `map` must be a live map; `json` null (an error) or a valid NUL-terminated string; `before` null or one; `error`
/// null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_add_layer(
    map: *const LvlMap,
    json: *const c_char,
    before: *const c_char,
    error: *mut *mut c_char,
) -> bool {
    // SAFETY: guaranteed by the caller.
    let (json, before) = unsafe { (string(json), string(before)) };
    // SAFETY: guaranteed by the caller.
    unsafe {
        edit(map, error, |map| {
            let json = required(json, "layer JSON")?;
            map.add_layer_json(&json, before.as_deref()).map_err(|e| e.to_string())
        })
    }
}

/// Removes the layer `id`. Its buckets are dropped; nothing is rebuilt.
///
/// # Safety
/// `map` must be a live map; `id` null (an error) or a valid NUL-terminated string; `error` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_remove_layer(map: *const LvlMap, id: *const c_char, error: *mut *mut c_char) -> bool {
    // SAFETY: guaranteed by the caller.
    let id = unsafe { string(id) };
    // SAFETY: guaranteed by the caller.
    unsafe {
        edit(map, error, |map| {
            let id = required(id, "layer id")?;
            map.remove_layer(&id).map_err(|e| e.to_string())
        })
    }
}

/// Sets a property (or common field) of layer `layer` to `value`, JSON text (UTF-8): `"\"#ff0000\""` (a string keeps
/// its quotes), `"2.5"`, `"false"`, `"[2, 1]"`, an expression as a string such as `"\"get('lanes') * 2\""`, or
/// `"null"` to reset it to its default (a null `value` does the same). `name` is any layer key except `id`, `type` and
/// `source`; nested keys use dots (`text_background.radius`), and unknown keys are errors.
///
/// A paint value fades from the old one over the layer's `transition`, with no tile work. Other changes rebuild the
/// layer alone in the tiles in view, which draw the old version until then.
///
/// # Safety
/// `map` must be a live map; `layer` and `name` null (an error) or valid NUL-terminated strings; `value` null or one;
/// `error` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_set_layer_property(
    map: *const LvlMap,
    layer: *const c_char,
    name: *const c_char,
    value: *const c_char,
    error: *mut *mut c_char,
) -> bool {
    // SAFETY: guaranteed by the caller.
    let (layer, name, value) = unsafe { (string(layer), string(name), string(value)) };
    // SAFETY: guaranteed by the caller.
    unsafe {
        edit(map, error, |map| {
            let (layer, name) = (required(layer, "layer id")?, required(name, "property name")?);
            let value = match value {
                Some(text) => serde_json::from_str(&text).map_err(|e| format!("the value isn't JSON ({e}): {text}"))?,
                None => serde_json::Value::Null,
            };
            map.set_layer_property(&layer, &name, value).map_err(|e| e.to_string())
        })
    }
}

/// Sets the filter of layer `layer` from expression text (UTF-8), such as `class == 'park'`. Null or an empty string
/// removes it. The layer is rebuilt alone in the tiles in view.
///
/// # Safety
/// `map` must be a live map; `layer` null (an error) or a valid NUL-terminated string; `filter` null or one; `error`
/// null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_set_filter(
    map: *const LvlMap,
    layer: *const c_char,
    filter: *const c_char,
    error: *mut *mut c_char,
) -> bool {
    // SAFETY: guaranteed by the caller.
    let (layer, filter) = unsafe { (string(layer), string(filter)) };
    // SAFETY: guaranteed by the caller.
    unsafe {
        edit(map, error, |map| {
            let layer = required(layer, "layer id")?;
            map.set_filter(&layer, filter.as_deref().unwrap_or_default()).map_err(|e| e.to_string())
        })
    }
}

/// Adds the source `id` from JSONC (UTF-8): one source object, as in a style's `sources` (a vector source from a
/// TileJSON URL or URL templates, or GeoJSON). It loads nothing until a layer draws it.
///
/// # Safety
/// `map` must be a live map; `id` and `json` null (an error) or valid NUL-terminated strings; `error` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_add_source(
    map: *const LvlMap,
    id: *const c_char,
    json: *const c_char,
    error: *mut *mut c_char,
) -> bool {
    // SAFETY: guaranteed by the caller.
    let (id, json) = unsafe { (string(id), string(json)) };
    // SAFETY: guaranteed by the caller.
    unsafe {
        edit(map, error, |map| {
            let (id, json) = (required(id, "source id")?, required(json, "source JSON")?);
            map.add_source_json(&id, &json).map_err(|e| e.to_string())
        })
    }
}

/// Removes the source `id`, and its tiles. Layers that draw it must be removed first (the error names them).
///
/// # Safety
/// `map` must be a live map; `id` null (an error) or a valid NUL-terminated string; `error` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_remove_source(map: *const LvlMap, id: *const c_char, error: *mut *mut c_char) -> bool {
    // SAFETY: guaranteed by the caller.
    let id = unsafe { string(id) };
    // SAFETY: guaranteed by the caller.
    unsafe {
        edit(map, error, |map| {
            let id = required(id, "source id")?;
            map.remove_source(&id).map_err(|e| e.to_string())
        })
    }
}

/// Replaces the data of the style's GeoJSON source `source` with `len` bytes of GeoJSON text (UTF-8; a
/// `FeatureCollection`, a `Feature` or a geometry). The bytes are copied. Returns at once: the data is parsed and
/// indexed on a worker, and the map keeps showing the old data until the new data's tiles are ready.
///
/// Bad data, or a source the style doesn't have, is reported as a `source_error` event (`lvl_engine_poll_event`), and
/// the old data keeps showing. The data lasts until the style is replaced or the source removed.
///
/// # Safety
/// `map` must be a live map; `source` null (logged, nothing happens) or a valid NUL-terminated string; `json` null
/// (only with `len` 0) or `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_set_geojson(map: *const LvlMap, source: *const c_char, json: *const u8, len: usize) {
    guard((), || {
        // SAFETY: guaranteed by the caller.
        let Some(source) = (unsafe { string(source) }) else {
            log::error!("lvl_map_set_geojson: no source id (null)");
            return;
        };
        // SAFETY: guaranteed by the caller.
        let data = unsafe { bytes(json, len) }.to_vec();
        // SAFETY: guaranteed by the caller.
        unsafe { &*map }.map.set_geojson(&source, GeoJson::Bytes(data));
    });
}

/// The attributions of the sources `map` draws, as of its last frame: a JSON array of strings, in style order, each a
/// source's `attribution` from the style or else its TileJSON's. They may hold HTML links (`<a href="…">`). Data such
/// as OpenStreetMap's must be credited where the map is shown, so show them (an ⓘ button is usual). The
/// `attributions_changed` event tells of changes. Free the string with `lvl_string_free`.
///
/// # Safety
/// `map` must be a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_attributions(map: *const LvlMap) -> *mut c_char {
    guard(std::ptr::null_mut(), || {
        // SAFETY: guaranteed by the caller.
        let attributions = unsafe { &*map }.map.attributions();
        super::c_string(&serde_json::Value::from(attributions).to_string())
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::CStr;
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::capi::{
        LvlBackend, LvlEngineConfig, LvlHost, lvl_engine_free, lvl_engine_new, lvl_engine_poll_event, lvl_map_free,
        lvl_map_new, lvl_map_set_style_json, lvl_string_free,
    };

    /// The message in `*error`, freed.
    ///
    /// # Safety
    /// `*error` must be null or a string from Level.
    unsafe fn take(error: &mut *mut c_char) -> String {
        assert!(!error.is_null(), "an error was expected");
        // SAFETY: guaranteed by the caller.
        let message = unsafe { CStr::from_ptr(*error) }.to_string_lossy().into_owned();
        // SAFETY: as above; freed once.
        unsafe { lvl_string_free(*error) };
        *error = null_mut();
        message
    }

    /// Every style edit and GeoJSON call, with its errors, without a GPU surface.
    #[test]
    fn style_edits_and_geojson() {
        let host =
            LvlHost { ctx: null_mut(), fetch: None, cancel: None, wake: None, request_vsync: None, release: None };
        let config = LvlEngineConfig { cache_dir: null(), cache_max_bytes: 0, backend: LvlBackend::Auto, host };
        // SAFETY: valid config; every handle below is live when used and freed once; strings are NUL-terminated.
        unsafe {
            let engine = lvl_engine_new(&config);
            let map = lvl_map_new(engine, null());
            let mut error: *mut c_char = null_mut();
            let style = c"{ \"version\": 1,
                \"sources\": { \"shapes\": { \"type\": \"geojson\", \"data\": { \"type\": \"FeatureCollection\", \"features\": [] } } },
                \"layers\": [{ \"id\": \"land\", \"type\": \"background\", \"color\": \"#ffffff\" }] }";
            assert!(lvl_map_set_style_json(map, style.as_ptr(), &mut error));

            // Layers: added on top, and below another; changed, filtered and removed.
            let fill = c"{ \"id\": \"fill\", \"type\": \"fill\", \"source\": \"shapes\", \"color\": \"#ff0000\" }";
            assert!(lvl_map_add_layer(map, fill.as_ptr(), null(), &mut error));
            assert!(error.is_null());
            let line = c"{ \"id\": \"line\", \"type\": \"line\", \"source\": \"shapes\" }";
            assert!(lvl_map_add_layer(map, line.as_ptr(), c"fill".as_ptr(), &mut error));
            assert!(!lvl_map_add_layer(map, fill.as_ptr(), null(), &mut error));
            assert!(take(&mut error).contains("already a layer"));
            assert!(!lvl_map_add_layer(map, line.as_ptr(), c"sky".as_ptr(), &mut error));
            assert!(take(&mut error).contains("sky"));
            assert!(!lvl_map_add_layer(map, null(), null(), null_mut()));

            let (layer, color, opacity) = (c"fill".as_ptr(), c"color".as_ptr(), c"opacity".as_ptr());
            assert!(lvl_map_set_layer_property(map, layer, color, c"\"#00ff00\"".as_ptr(), &mut error));
            assert!(error.is_null());
            assert!(lvl_map_set_layer_property(map, layer, opacity, c"0.5".as_ptr(), &mut error));
            assert!(lvl_map_set_layer_property(map, layer, opacity, null(), &mut error), "null resets it");
            assert!(!lvl_map_set_layer_property(map, layer, color, c"#00ff00".as_ptr(), &mut error));
            assert!(take(&mut error).contains("isn't JSON"));
            assert!(!lvl_map_set_layer_property(map, c"fil".as_ptr(), color, c"\"#00ff00\"".as_ptr(), &mut error));
            assert!(take(&mut error).contains("did you mean \"fill\""));
            assert!(!lvl_map_set_layer_property(map, layer, c"text_size".as_ptr(), c"12".as_ptr(), &mut error));
            assert!(take(&mut error).contains("text_size"));
            assert!(!lvl_map_set_layer_property(map, layer, null(), c"1".as_ptr(), null_mut()));

            assert!(lvl_map_set_filter(map, layer, c"kind == 'park'".as_ptr(), &mut error));
            assert!(lvl_map_set_filter(map, layer, null(), &mut error), "null removes it");
            assert!(lvl_map_set_filter(map, layer, c"".as_ptr(), &mut error));
            assert!(!lvl_map_set_filter(map, c"land".as_ptr(), c"kind == 'park'".as_ptr(), &mut error));
            assert!(take(&mut error).contains("background"));

            // Sources: one in use can't go; one added and removed again.
            assert!(!lvl_map_remove_source(map, c"shapes".as_ptr(), &mut error));
            assert!(take(&mut error).contains("used by"));
            let points = c"{ \"type\": \"geojson\", \"data\": { \"type\": \"FeatureCollection\", \"features\": [] } }";
            assert!(lvl_map_add_source(map, c"points".as_ptr(), points.as_ptr(), &mut error));
            assert!(!lvl_map_add_source(map, c"points".as_ptr(), points.as_ptr(), &mut error));
            assert!(take(&mut error).contains("already a source"));
            assert!(!lvl_map_add_source(map, c"bad".as_ptr(), c"{ \"type\": \"raster\" ".as_ptr(), &mut error));
            take(&mut error);
            assert!(lvl_map_remove_source(map, c"points".as_ptr(), &mut error));
            assert!(!lvl_map_remove_source(map, c"points".as_ptr(), &mut error));
            take(&mut error);
            assert!(lvl_map_remove_layer(map, c"line".as_ptr(), &mut error));
            assert!(!lvl_map_remove_layer(map, c"line".as_ptr(), &mut error));
            assert!(take(&mut error).contains("line"));
            assert!(!lvl_map_remove_layer(map, null(), null_mut()));

            // GeoJSON is taken at once; a source the style doesn't have is a `source_error` event.
            let data = br#"{ "type": "FeatureCollection", "features": [] }"#;
            lvl_map_set_geojson(map, c"shapes".as_ptr(), data.as_ptr(), data.len());
            lvl_map_set_geojson(map, null(), data.as_ptr(), data.len());
            lvl_map_set_geojson(map, c"nowhere".as_ptr(), null(), 0);
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut reported = None;
            while reported.is_none() && Instant::now() < deadline {
                let event = lvl_engine_poll_event(engine);
                if event.is_null() {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                let text = CStr::from_ptr(event).to_string_lossy().into_owned();
                lvl_string_free(event);
                let json: serde_json::Value = serde_json::from_str(&text).expect("events are JSON");
                if json["type"] == "source_error" {
                    reported = Some(json);
                }
            }
            let reported = reported.expect("a source_error event");
            assert_eq!(reported["source"], "nowhere", "{reported}");
            assert!(reported["message"].as_str().is_some_and(|m| m.contains("no GeoJSON source")), "{reported}");

            // No frame drawn yet (no surface): nothing to credit.
            let attributions = lvl_map_attributions(map);
            assert_eq!(CStr::from_ptr(attributions).to_str(), Ok("[]"));
            lvl_string_free(attributions);

            lvl_map_free(map);
            lvl_engine_free(engine);
        }
    }
}
