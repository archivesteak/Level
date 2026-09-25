package com.monogon.level

import androidx.compose.runtime.Composable
import androidx.compose.runtime.Stable
import androidx.compose.runtime.remember
import com.monogon.level.internal.Native

/** A point on Earth, in degrees. */
data class LngLat(val lng: Double, val lat: Double)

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

/** What a map draws: a style that ships with Level, or a Level Style document. */
sealed interface LevelStyle {
    /** Level Light: a quiet, neutral base map. Its `dark` theme is Level Dark. */
    data object Light : LevelStyle

    /** A Level Style document ([jsonc], see Level's `docs/STYLE.md`). */
    data class Json(val jsonc: String) : LevelStyle
}

/** Reads and moves a [LevelMap]'s camera. Create it with [rememberLevelMapState]; use it on the main thread. */
@Stable
class LevelMapState(initialCamera: Camera) {
    /** The native map while the [LevelMap] is in composition, else 0. */
    internal var handle: Long = 0L
        set(value) {
            field = value
            if (value != 0L) {
                pending?.let { jump(value, it) }
                pending = null
            }
        }
    private var pending: Camera? = null
    private var lastKnown: Camera = initialCamera
    private val buffer = DoubleArray(5)

    /** The camera the map starts at. */
    val initialCamera: Camera = initialCamera

    /** The camera as of the last frame drawn. */
    val camera: Camera
        get() {
            if (handle != 0L) {
                Native.mapCamera(handle, buffer)
                lastKnown = Camera(LngLat(buffer[0], buffer[1]), buffer[2], buffer[3], buffer[4])
            }
            return pending ?: lastKnown
        }

    /** Moves the camera at once, stopping any animation or fling. */
    fun jumpTo(camera: Camera) {
        if (handle != 0L) jump(handle, camera) else pending = camera
    }

    private fun jump(handle: Long, camera: Camera) {
        Native.mapJumpTo(handle, camera.center.lng, camera.center.lat, camera.zoom, camera.bearing, camera.pitch)
        lastKnown = camera
    }
}

/** A [LevelMapState] that survives recomposition, starting at [initialCamera] (the whole world by default). */
@Composable
fun rememberLevelMapState(initialCamera: Camera = Camera(LngLat(0.0, 0.0), 0.0)): LevelMapState =
    remember { LevelMapState(initialCamera) }
