//! Rendered-feature queries (`docs/PLAN.md` §4.8): the features a map draws at a point or in a box, as JSON.

use std::ffi::c_char;
use std::ptr::null_mut;

use level::{DVec2, QueryRegion};

use super::{LvlMap, c_string, guard, string};

/// The features the map draws within `radius` points of `x`, `y` now, topmost layer first, as a JSON array of
/// `{"layer", "source", "source_layer", "id", "geometry", "properties", "state"}` (`source_layer` and `id` null when
/// there's none; `geometry` is `"point"`, `"line"` or `"polygon"`; `state` the feature state, `{}` when it has none).
/// Free it with `lvl_string_free`. Only the `layer_count` layers named in `layers` (UTF-8 ids) are searched; null
/// `layers` searches them all. Markers aren't features (see `lvl_map_markers_at`). **Blocks** until the GPU thread
/// answers: at most about a frame.
///
/// # Safety
/// `map` must be a live map; `layers` null or valid for `layer_count` NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_query_point(
    map: *const LvlMap,
    x: f64,
    y: f64,
    radius: f64,
    layers: *const *const c_char,
    layer_count: usize,
) -> *mut c_char {
    let region = QueryRegion::Point { position: DVec2::new(x, y), radius: radius.max(0.0) };
    // SAFETY: guaranteed by the caller.
    unsafe { query(map, region, layers, layer_count) }
}

/// The features the map draws in the box with corners `x0`, `y0` and `x1`, `y1` (points) now, as
/// `lvl_map_query_point` gives them.
///
/// # Safety
/// `map` must be a live map; `layers` null or valid for `layer_count` NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_query_box(
    map: *const LvlMap,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    layers: *const *const c_char,
    layer_count: usize,
) -> *mut c_char {
    let (a, b) = (DVec2::new(x0, y0), DVec2::new(x1, y1));
    let region = QueryRegion::Box { min: a.min(b), max: a.max(b) };
    // SAFETY: guaranteed by the caller.
    unsafe { query(map, region, layers, layer_count) }
}

/// # Safety
/// As `lvl_map_query_point`.
unsafe fn query(map: *const LvlMap, region: QueryRegion, layers: *const *const c_char, count: usize) -> *mut c_char {
    guard(null_mut(), || {
        let layers: Option<Vec<String>> = (!layers.is_null()).then(|| {
            // SAFETY: guaranteed by the caller.
            let names = unsafe { std::slice::from_raw_parts(layers, count) };
            // SAFETY: guaranteed by the caller.
            names.iter().filter_map(|&name| unsafe { string(name) }).collect()
        });
        let layers: Option<Vec<&str>> = layers.as_ref().map(|ids| ids.iter().map(String::as_str).collect());
        // SAFETY: guaranteed by the caller.
        let found = unsafe { &*map }.map.query_rendered_features(region, layers.as_deref());
        c_string(&crate::json::features(&found))
    })
}
