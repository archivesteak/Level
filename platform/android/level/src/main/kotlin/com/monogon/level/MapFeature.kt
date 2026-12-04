package com.monogon.level

import org.json.JSONArray
import org.json.JSONObject

/**
 * A feature a map draws: from [LevelMapState.queryRenderedFeatures], or under a tap in [MapClick.features].
 *
 * [id] is a vector tile feature's number (a [Long]), or a GeoJSON feature's `id` (or `promote_id` property) as in the
 * data; null when it has none. [properties] hold [String]s, [Long]s, [Double]s, [Boolean]s, and for GeoJSON also
 * [List]s and [Map]s of those. [state] is its feature state ([LevelMapState.setFeatureState]), empty when it has none.
 */
data class MapFeature(
    /** The id of the style layer that draws it. */
    val layer: String,
    /** Its source's id. */
    val source: String,
    /** Its tile layer, for vector sources. */
    val sourceLayer: String?,
    val id: Any?,
    val geometry: Geometry,
    val properties: Map<String, Any?>,
    val state: Map<String, Any?> = emptyMap(),
) {
    /** A feature's geometry type. */
    enum class Geometry { Point, Line, Polygon }
}

/** Features as `json.rs` in `level-ffi` writes them. */
internal fun mapFeatures(array: JSONArray?): List<MapFeature> {
    if (array == null) return emptyList()
    return List(array.length()) { i ->
        val o = array.getJSONObject(i)
        MapFeature(
            layer = o.getString("layer"),
            source = o.getString("source"),
            sourceLayer = o.opt("source_layer").takeUnless { it == JSONObject.NULL } as String?,
            id = kotlinValue(o.opt("id")),
            geometry = when (o.getString("geometry")) {
                "point" -> MapFeature.Geometry.Point
                "line" -> MapFeature.Geometry.Line
                else -> MapFeature.Geometry.Polygon
            },
            properties = o.optJSONObject("properties")?.let(::kotlinMap) ?: emptyMap(),
            state = o.optJSONObject("state")?.let(::kotlinMap) ?: emptyMap(),
        )
    }
}

/** A JSON object as a Kotlin map, as [MapFeature.properties] holds values. */
internal fun kotlinMap(o: JSONObject): Map<String, Any?> = buildMap { for (key in o.keys()) put(key, kotlinValue(o.opt(key))) }

/** A JSON value as Kotlin: integers as [Long], `null` as null, arrays and objects as [List]s and [Map]s. */
private fun kotlinValue(value: Any?): Any? = when (value) {
    null, JSONObject.NULL -> null
    is Int -> value.toLong()
    is JSONArray -> List(value.length()) { kotlinValue(value.opt(it)) }
    is JSONObject -> kotlinMap(value)
    else -> value
}
