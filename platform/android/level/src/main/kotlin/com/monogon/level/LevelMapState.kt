package com.monogon.level

import android.util.Log
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.DpOffset
import androidx.compose.ui.unit.DpRect
import androidx.compose.ui.unit.dp
import com.monogon.level.internal.Native
import org.json.JSONArray
import org.json.JSONObject

/** A point on Earth, in degrees. */
data class LngLat(val lng: Double, val lat: Double)

/** The area between two meridians and two parallels, in degrees. [west] > [east] crosses the antimeridian. */
data class LngLatBounds(val west: Double, val south: Double, val east: Double, val north: Double)

/**
 * Where a map looks: its [center], [zoom] (the world is 512 · 2^zoom dp wide), [bearing] (degrees clockwise from north
 * at the top of the map) and [pitch] (degrees of tilt from looking straight down).
 */
data class Camera(
    val center: LngLat,
    val zoom: Double,
    val bearing: Double = 0.0,
    val pitch: Double = 0.0,
)

/** How a camera move gets there. */
enum class CameraMove {
    /** At once. */
    Jump,

    /** Eased, with the platform's curve. */
    Ease,

    /** Zooming out and back in on the way for long distances. */
    Fly,
}

/** Why the camera last moved. */
enum class CameraMoveReason {
    /** The user: a gesture, its momentum, or an animation a gesture started (a double-tap zoom, snapping north). */
    Gesture,

    /** An animation the app started ([LevelMapState.easeTo], [LevelMapState.flyTo], an animated fit). */
    Animation,

    /** An immediate change the app made ([LevelMapState.jumpTo], new constraints or padding). */
    Api,
}

/**
 * Limits for the camera: its zoom and pitch ranges, and the [bounds] its centre stays in (the edges of the view may
 * go past them).
 */
data class CameraConstraints(
    val minZoom: Double = 0.0,
    val maxZoom: Double = 22.0,
    val minPitch: Double = 0.0,
    val maxPitch: Double = 60.0,
    val bounds: LngLatBounds? = null,
)

/** What a map draws: a style that ships with Level, or a Level Style document. */
sealed interface LevelStyle {
    /** Level Light: a quiet, neutral base map. Its `dark` theme is Level Dark. */
    data object Light : LevelStyle

    /** A Level Style document ([jsonc], see Level's `docs/STYLE.md`). */
    data class Json(val jsonc: String) : LevelStyle
}

/**
 * Reads and moves a [LevelMap]'s camera. Create it with [rememberLevelMapState]; use it on the main thread. It can
 * outlive its map (kept in a ViewModel, say): a map that takes it up again starts where the last one left the camera.
 *
 * Every call applies at once: [camera], [project] and [unproject] see it straight away, and the map shows it in its
 * next frame. Compose code that reads [camera], [isMoving] or [moveReason] recomposes when they change, at most once a
 * frame. Calls made before the map is on screen apply when it gets there.
 */
@Stable
class LevelMapState(initialCamera: Camera) {
    /** The native map while the [LevelMap] is in composition, else 0. */
    internal var handle: Long = 0L
        set(value) {
            field = value
            if (value != 0L) {
                val calls = pending.toList()
                pending.clear()
                calls.forEach { it(value) }
                refresh()
            }
        }
    private val pending = ArrayList<(Long) -> Unit>()
    private val buffer = DoubleArray(5)
    private val point = DoubleArray(4)

    /** The camera the map starts at. */
    val initialCamera: Camera = initialCamera

    /** The camera now. */
    var camera: Camera by mutableStateOf(initialCamera)
        private set

    /** [camera], unobserved: where a map that takes this state up starts (the last one's camera, or the initial one). */
    internal var startCamera: Camera = initialCamera
        private set

    /** The camera is moving: a gesture, momentum or an animation. False once everything has settled. */
    var isMoving: Boolean by mutableStateOf(false)
        private set

    /**
     * The attributions of the sources the map draws, in style order: each source's `attribution` in the style, or
     * else its TileJSON's. They may hold HTML links. Data such as OpenStreetMap's must be credited where the map is
     * shown: [LevelMap] shows these behind a [LevelAttribution] button unless the app shows them itself.
     */
    var attributions: List<String> by mutableStateOf(emptyList())
        private set

    /**
     * What the map shows of the style's layers with an `accessibility` label, as of the map last coming to rest,
     * topmost layer first. [LevelMap] offers each to TalkBack where it is; an app can read them to offer them its own
     * way.
     */
    var accessibleFeatures: List<AccessibleMapFeature> by mutableStateOf(emptyList())
        private set

    /** Why the camera last moved, or null if it hasn't. */
    var moveReason: CameraMoveReason? by mutableStateOf(null)
        private set

    /** The camera's limits. The camera moves inside new limits at once. */
    var constraints: CameraConstraints = CameraConstraints()
        set(value) {
            field = value
            call { handle ->
                val b = value.bounds
                Native.mapSetConstraints(
                    handle,
                    value.minZoom,
                    value.maxZoom,
                    value.minPitch,
                    value.maxPitch,
                    b != null,
                    b?.west ?: 0.0,
                    b?.south ?: 0.0,
                    b?.east ?: 0.0,
                    b?.north ?: 0.0,
                )
            }
        }

    /** Moves the camera at once, stopping any animation or fling. */
    fun jumpTo(camera: Camera) = move(camera) { handle, c ->
        Native.mapJumpTo(handle, c.center.lng, c.center.lat, c.zoom, c.bearing, c.pitch)
    }

    /**
     * Eases to [camera] over [durationMillis] (0: the platform's default), with Material's emphasized-decelerate curve.
     * A touch stops it.
     */
    fun easeTo(camera: Camera, durationMillis: Int = 0) = move(camera) { handle, c ->
        Native.mapEaseTo(handle, c.center.lng, c.center.lat, c.zoom, c.bearing, c.pitch, durationMillis)
    }

    /**
     * Flies to [camera], zooming out and back in on the way for long distances, over [durationMillis] (0: by the
     * distance). A touch stops it.
     */
    fun flyTo(camera: Camera, durationMillis: Int = 0) = move(camera) { handle, c ->
        Native.mapFlyTo(handle, c.center.lng, c.center.lat, c.zoom, c.bearing, c.pitch, durationMillis)
    }

    /**
     * Moves so that [bounds] fits the view inside the map's content padding plus [padding] on every side, keeping the
     * bearing, without pitch.
     */
    fun fit(bounds: LngLatBounds, padding: Dp = 0.dp, move: CameraMove = CameraMove.Ease, durationMillis: Int = 0) =
        call { handle ->
            val p = padding.value.toDouble()
            Native.mapFitBounds(
                handle, bounds.west, bounds.south, bounds.east, bounds.north, p, p, p, p, move.ordinal, durationMillis,
            )
            refresh()
        }

    /** Like the other [fit], around [points]. Does nothing if there are none. */
    fun fit(points: List<LngLat>, padding: Dp = 0.dp, move: CameraMove = CameraMove.Ease, durationMillis: Int = 0) =
        call { handle ->
            if (points.isEmpty()) return@call
            val p = padding.value.toDouble()
            val lngLat = DoubleArray(points.size * 2) { i -> if (i % 2 == 0) points[i / 2].lng else points[i / 2].lat }
            Native.mapFitPoints(handle, lngLat, p, p, p, p, move.ordinal, durationMillis)
            refresh()
        }

    /** Stops any animation or fling where it is. */
    fun cancelAnimations() = call { handle ->
        Native.mapCancelTransitions(handle)
        refresh()
    }

    /** Where [point] is on the map's screen now, in dp from its top-left, or null if it's behind the camera. */
    fun project(point: LngLat): DpOffset? {
        val handle = handle.takeIf { it != 0L } ?: return null
        if (!Native.mapProject(handle, point.lng, point.lat, this.point)) return null
        return DpOffset(this.point[0].toFloat().dp, this.point[1].toFloat().dp)
    }

    /** The point on the map at [offset] (dp from the map's top-left), or null above the horizon. */
    fun unproject(offset: DpOffset): LngLat? {
        val handle = handle.takeIf { it != 0L } ?: return null
        if (!Native.mapUnproject(handle, offset.x.value.toDouble(), offset.y.value.toDouble(), point)) return null
        return LngLat(point[0], point[1])
    }

    /** The smallest bounds holding everything in view now (null before the map is on screen). */
    val visibleBounds: LngLatBounds?
        get() {
            val handle = handle.takeIf { it != 0L } ?: return null
            Native.mapVisibleBounds(handle, point)
            return LngLatBounds(point[0], point[1], point[2], point[3])
        }

    /**
     * The features the map draws within [radius] of [offset] (dp from the map's top-left) now, topmost layer first:
     * fills, lines and circles as drawn, labels and icons where they're shown. Only [layers] (style layer ids) are
     * searched when given. Empty before the map is on screen. Markers aren't features.
     *
     * It waits for the map's render thread, at most about a frame. Taps don't need it: [MapClick.features] has the
     * interactive layers' features.
     */
    fun queryRenderedFeatures(offset: DpOffset, radius: Dp = 0.dp, layers: List<String>? = null): List<MapFeature> {
        val handle = handle.takeIf { it != 0L } ?: return emptyList()
        val x = offset.x.value.toDouble()
        val y = offset.y.value.toDouble()
        val json = Native.mapQueryPoint(handle, x, y, radius.value.toDouble(), layers?.toTypedArray())
        return mapFeatures(JSONArray(json))
    }

    /** Like the other [queryRenderedFeatures], in [rect] (dp from the map's top-left). */
    fun queryRenderedFeatures(rect: DpRect, layers: List<String>? = null): List<MapFeature> {
        val handle = handle.takeIf { it != 0L } ?: return emptyList()
        val json = Native.mapQueryBox(
            handle,
            rect.left.value.toDouble(),
            rect.top.value.toDouble(),
            rect.right.value.toDouble(),
            rect.bottom.value.toDouble(),
            layers?.toTypedArray(),
        )
        return mapFeatures(JSONArray(json))
    }

    /** Runs [block] on the map now, or once it's on screen. */
    private fun call(block: (Long) -> Unit) {
        val handle = handle
        if (handle != 0L) block(handle) else pending += block
    }

    private fun move(camera: Camera, block: (Long, Camera) -> Unit) = call { handle ->
        block(handle, camera)
        refresh()
    }

    /** Reads the camera from the map. */
    internal fun refresh() {
        val handle = handle.takeIf { it != 0L } ?: return
        Native.mapCamera(handle, buffer)
        val now = Camera(LngLat(buffer[0], buffer[1]), buffer[2], buffer[3], buffer[4])
        if (now != camera) camera = now
        startCamera = now
    }

    /** The map [map] is this state's now: what it credits and offers is its own. */
    internal fun attached(map: Long) {
        attributions = strings(JSONArray(Native.mapAttributions(map)))
        accessibleFeatures = emptyList()
    }

    /** The map's `attributions_changed` event. */
    internal fun onAttributions(list: JSONArray?) {
        val new = strings(list)
        if (new != attributions) attributions = new
    }

    /** The map's `accessible_features` event. */
    internal fun onAccessibleFeatures(list: JSONArray?) {
        accessibleFeatures = accessibleMapFeatures(list)
    }

    private fun strings(array: JSONArray?): List<String> =
        if (array == null) emptyList() else List(array.length()) { array.getString(it) }

    /** A map event for this map (see `json.rs` in `level-ffi`). */
    internal fun onCameraEvent(type: String, reason: String?) {
        when (type) {
            "camera_changed" -> {
                isMoving = true
                moveReason = when (reason) {
                    "gesture" -> CameraMoveReason.Gesture
                    "animation" -> CameraMoveReason.Animation
                    else -> CameraMoveReason.Api
                }
                refresh()
            }
            "camera_idle" -> {
                isMoving = false
                refresh()
            }
        }
    }

    // Runtime style editing (Level's `docs/STYLE.md` §13).
    //
    // Edits change the style the map shows now, redoing as little as they need: a paint value fades to its new value
    // with no tile work, and a layout change rebuilds that layer alone while the old version keeps drawing. A new
    // style (the map's `style` changing) drops them; content composables such as [GeoJsonSource] and [StyleLayer] apply
    // theirs again. Edits made before the map shows its style apply once it does, and their errors are then logged.

    /** Counts the styles the map has shown, so content that edits the style knows to edit it again. 0 before any. */
    internal var styleGeneration: Int by mutableIntStateOf(0)
        private set

    /** The map whose style edits apply to at once: the one on screen, once it shows its style. */
    private var styleHandle: Long = 0L
    private val pendingEdits = ArrayList<(Long) -> Unit>()

    /** The map [map] shows a new style: edits made before apply now. */
    internal fun styleShown(map: Long) {
        styleHandle = map
        styleGeneration++
        val edits = pendingEdits.toList()
        pendingEdits.clear()
        edits.forEach { it(map) }
    }

    /**
     * Adds a layer from JSONC: a layer object as in a style's `layers` (see Level's `docs/STYLE.md`). It goes below the
     * layer [before], or on top. The tiles in view build it alone.
     *
     * @throws IllegalArgumentException when the layer is invalid, its id is taken or [before] isn't a layer. The style
     * is then unchanged.
     */
    fun addLayer(json: String, before: String? = null) = edit { Native.mapAddLayer(it, json, before) }

    /**
     * Removes the layer [id]. Nothing is rebuilt.
     *
     * @throws IllegalArgumentException when there's no such layer.
     */
    fun removeLayer(id: String) = edit { Native.mapRemoveLayer(it, id) }

    /**
     * Sets the property [name] of layer [layer] (any layer key but `id`, `type` and `source`; nested keys use dots, as
     * in `text_background.radius`) to [value]: a number, a boolean, a string (a colour such as `"#ff0000"`, or an
     * expression such as `"get('lanes') * 2"`), a Compose `Color`, a list, or null to reset it to its default. A paint
     * value fades from the old one over the layer's `transition`; other changes rebuild the layer alone.
     *
     * @throws IllegalArgumentException when the layer doesn't exist, it has no such property, or the value is invalid
     * for it.
     */
    fun setLayerProperty(layer: String, name: String, value: Any?) {
        val json = styleValueJson(value)
        edit { Native.mapSetLayerProperty(it, layer, name, json) }
    }

    /**
     * Sets the filter of layer [layer] from expression text, such as `class == 'park'`; null or empty removes it.
     *
     * @throws IllegalArgumentException when the layer doesn't exist or is a background, or the filter is invalid.
     */
    fun setFilter(layer: String, filter: String?) = edit { Native.mapSetFilter(it, layer, filter) }

    /**
     * Adds the source [id] from JSONC: a source object as in a style's `sources` (vector tiles, or GeoJSON). It loads
     * nothing until a layer draws it.
     *
     * @throws IllegalArgumentException when the id is taken or the source is invalid.
     */
    fun addSource(id: String, json: String) = edit { Native.mapAddSource(it, id, json) }

    /**
     * Removes the source [id], and its tiles.
     *
     * @throws IllegalArgumentException when there's no such source, or layers still draw it.
     */
    fun removeSource(id: String) = edit { Native.mapRemoveSource(it, id) }

    /**
     * Replaces the data of the GeoJSON source [source] with [json] (a FeatureCollection, a Feature or a geometry). It's
     * parsed on a worker, and the map shows the old data until the new data's tiles are ready. Bad data, or a source
     * the style doesn't have, is logged, and the old data keeps showing.
     */
    fun setGeoJson(source: String, json: String) = setGeoJson(source, json.encodeToByteArray())

    /** [setGeoJson] with GeoJSON text as UTF-8 bytes (as read from a file or the network). */
    fun setGeoJson(source: String, data: ByteArray) = edit {
        Native.mapSetGeoJson(it, source, data)
        null
    }

    // Feature state (Level's `docs/STYLE.md` §12): small values the app sets per feature, such as `selected` or
    // `hover`, that paint reads as `state.selected`. A change shows at once, fading over the layer's `transition`, and
    // rebuilds nothing. Features are named by their source and their id: a vector tile feature's number, or a GeoJSON
    // feature's `id` (a [String] or a number) as [MapFeature.id] gives it. State lasts until it's removed, the source is
    // removed or the style changes, and applies to tiles that load later too.

    /**
     * Merges [state] into the state of feature [id] of source [source]: values are [Boolean]s, numbers, [String]s or
     * lists of those; a null value removes its key.
     *
     * @throws IllegalArgumentException when [id] isn't a number or a string.
     */
    fun setFeatureState(source: String, id: Any, state: Map<String, Any?>) {
        val idJson = featureIdJson(id)
        val stateJson = JSONObject().apply {
            for ((key, value) in state) put(key, if (value == null) JSONObject.NULL else JSONObject.wrap(value))
        }.toString()
        edit { Native.mapSetFeatureState(it, source, idJson, stateJson) }
    }

    /** Removes [key] from the state of feature [id] of source [source], or all of its state when [key] is null. */
    fun removeFeatureState(source: String, id: Any, key: String? = null) {
        val idJson = featureIdJson(id)
        edit { Native.mapRemoveFeatureState(it, source, idJson, key) }
    }

    /** The state of feature [id] of source [source], as the map has it (empty before the map shows its style). */
    fun featureState(source: String, id: Any): Map<String, Any?> {
        val handle = handle
        if (handle == 0L || handle != styleHandle) return emptyMap()
        val json = Native.mapFeatureState(handle, source, featureIdJson(id)) ?: return emptyMap()
        return kotlinMap(JSONObject(json))
    }

    private fun featureIdJson(id: Any): String = when (id) {
        is String -> JSONObject.quote(id)
        is Int, is Long, is Short, is Byte -> id.toString()
        is Number -> JSONObject.numberToString(id)
        else -> throw IllegalArgumentException("a feature id is a number or a string, not ${id::class.simpleName}")
    }

    /** Runs [block] (which returns null or an error) on the map now if it shows its style, or once it does. */
    private fun edit(block: (Long) -> String?) {
        val handle = handle
        if (handle != 0L && handle == styleHandle) {
            val error = block(handle)
            require(error == null) { error.orEmpty() }
        } else {
            pendingEdits += { map -> block(map)?.let { Log.e("Level", "style edit not made:\n$it") } }
        }
    }
}

/** A [LevelMapState] that survives recomposition, starting at [initialCamera] (the whole world by default). */
@Composable
fun rememberLevelMapState(initialCamera: Camera = Camera(LngLat(0.0, 0.0), 0.0)): LevelMapState =
    remember { LevelMapState(initialCamera) }
