package com.monogon.level

import androidx.compose.runtime.Composable
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.DpOffset
import androidx.compose.ui.unit.dp
import com.monogon.level.internal.Native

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
 * Reads and moves a [LevelMap]'s camera. Create it with [rememberLevelMapState]; use it on the main thread.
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

    /** The camera is moving: a gesture, momentum or an animation. False once everything has settled. */
    var isMoving: Boolean by mutableStateOf(false)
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
    }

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
}

/** A [LevelMapState] that survives recomposition, starting at [initialCamera] (the whole world by default). */
@Composable
fun rememberLevelMapState(initialCamera: Camera = Camera(LngLat(0.0, 0.0), 0.0)): LevelMapState =
    remember { LevelMapState(initialCamera) }
