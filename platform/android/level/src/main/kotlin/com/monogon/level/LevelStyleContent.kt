package com.monogon.level

import android.util.Log
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.toArgb
import com.monogon.level.internal.Native
import org.json.JSONArray
import org.json.JSONObject

/** A GeoJSON source without data. */
private const val EMPTY_GEOJSON_SOURCE =
    """{ "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } }"""

/**
 * The GeoJSON source [id] shows [data] (GeoJSON text: a FeatureCollection, a Feature or a geometry) while this is in
 * composition. A source the style doesn't have is added, and removed again when this leaves composition; put the
 * [StyleLayer]s that draw it after it.
 *
 * New data is parsed on a worker, and the map shows the old data until the new data's tiles are ready. Bad data is
 * logged, and the old data keeps showing. When the map's style changes, the source is added to the new style.
 */
@Composable
fun LevelMapScope.GeoJsonSource(id: String, data: String) {
    val generation = state.styleGeneration
    DisposableEffect(this, id, generation) {
        if (generation == 0) return@DisposableEffect onDispose { }
        // A source of this id the style has keeps its own settings, and takes the data.
        val added = Native.mapAddSource(handle, id, EMPTY_GEOJSON_SOURCE) == null
        onDispose {
            // A new style has dropped it already.
            if (added && state.styleGeneration == generation) {
                Native.mapRemoveSource(handle, id)?.let { Log.w("Level", "source $id not removed:\n$it") }
            }
        }
    }
    DisposableEffect(this, id, generation, data) {
        if (generation != 0) Native.mapSetGeoJson(handle, id, data.encodeToByteArray())
        onDispose { }
    }
}

/**
 * The style layer [json] (JSONC: a layer object as in a style's `layers`, see Level's `docs/STYLE.md`) is on the map
 * while this is in composition, below the layer [before] or on top. The tiles in view build it alone, and a new [json]
 * replaces it. An invalid layer is logged, and not shown. When the map's style changes, the layer is added to the new
 * style.
 */
@Composable
fun LevelMapScope.StyleLayer(json: String, before: String? = null) {
    val generation = state.styleGeneration
    DisposableEffect(this, json, before, generation) {
        if (generation == 0) return@DisposableEffect onDispose { }
        val error = Native.mapAddLayer(handle, json, before)
        if (error != null) {
            Log.e("Level", "layer not added:\n$error")
            return@DisposableEffect onDispose { }
        }
        val id = runCatching { JSONObject(json).getString("id") }.getOrNull()
        onDispose {
            // A new style has dropped it already.
            if (id != null && state.styleGeneration == generation) {
                Native.mapRemoveLayer(handle, id)?.let { Log.w("Level", "layer $id not removed:\n$it") }
            }
        }
    }
}

/** [value] as JSON text for a style property (see [LevelMapState.setLayerProperty]). */
internal fun styleValueJson(value: Any?): String = when (value) {
    null -> "null"
    is String -> JSONObject.quote(value)
    is Color -> JSONObject.quote(hexColor(value))
    is Boolean, is Int, is Long, is Short, is Byte -> value.toString()
    is Float -> {
        require(value.isFinite()) { "style values are finite numbers, not $value" }
        value.toString()
    }
    is Double -> {
        require(value.isFinite()) { "style values are finite numbers, not $value" }
        value.toString()
    }
    is JSONObject, is JSONArray -> value.toString()
    is Iterable<*> -> value.joinToString(", ", "[", "]") { styleValueJson(it) }
    is Array<*> -> value.joinToString(", ", "[", "]") { styleValueJson(it) }
    is FloatArray -> value.joinToString(", ", "[", "]") { styleValueJson(it) }
    is DoubleArray -> value.joinToString(", ", "[", "]") { styleValueJson(it) }
    is IntArray -> value.joinToString(", ", "[", "]")
    is Map<*, *> -> value.entries.joinToString(", ", "{", "}") { (k, v) ->
        JSONObject.quote(k.toString()) + ": " + styleValueJson(v)
    }
    else -> throw IllegalArgumentException("${value::class.java.simpleName} isn't a style value")
}

/** `#rrggbbaa`. */
private fun hexColor(color: Color): String {
    val argb = color.toArgb()
    val rgba = (argb shl 8) or (argb ushr 24)
    return "#" + rgba.toUInt().toString(16).padStart(8, '0')
}
