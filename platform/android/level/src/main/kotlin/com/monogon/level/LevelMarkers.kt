package com.monogon.level

import android.graphics.Bitmap
import androidx.compose.foundation.layout.Box
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.graphics.rememberGraphicsLayer
import androidx.compose.ui.layout.layout
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.DpOffset
import androidx.compose.ui.unit.IntSize
import com.monogon.level.internal.Native
import kotlin.math.roundToInt

/**
 * What a [LevelMap]'s content can put on the map: [Marker]s the engine draws, and [MarkerView]s, live composables the
 * map moves with it frame by frame. Markers take part in label placement: labels keep clear of them.
 */
@Stable
class LevelMapScope internal constructor(
    internal val engine: LevelEngine,
    internal val state: LevelMapState,
    internal val handle: Long,
) {
    /** Physical px per dp. */
    internal var density: Float = 1f

    /** Marker click handlers, by marker id. */
    internal val clicks = HashMap<Long, () -> Unit>()

    /** Where the view markers go, by marker id. */
    internal val views = HashMap<Long, ViewPlace>()

    /** Bumped by whatever may move view markers: touches, camera calls and events, marker changes. */
    internal var activity by mutableIntStateOf(0)

    internal fun bump() {
        activity++
    }
}

/** Where a view marker is drawn, set every frame it moves, read only when laying out and drawing it. */
internal class ViewPlace {
    var x by mutableFloatStateOf(0f)
    var y by mutableFloatStateOf(0f)
    var rotation by mutableFloatStateOf(0f)

    /** Hidden until the first layout says where it goes. */
    var alpha by mutableFloatStateOf(0f)

    /**
     * The engine knows the view's measured size. Until then it would place the view as if it had none, off its anchor,
     * so it stays hidden.
     */
    var sized = false

    /** Sets the place from the engine's values (dp, degrees, 0–1); returns whether it changed. */
    fun set(x: Float, y: Float, rotation: Float, opacity: Float): Boolean {
        val alpha = if (sized) opacity else 0f
        val changed = x != this.x || y != this.y || rotation != this.rotation || alpha != this.alpha
        this.x = x
        this.y = y
        this.rotation = rotation
        this.alpha = alpha
        return changed
    }
}

/**
 * What a [Marker] shows. Anything the app can draw works: a bitmap, SVG path data, an icon registered with
 * [LevelEngine], or a composable rendered to an image ([rememberMarkerIcon]).
 */
sealed interface MarkerIcon {
    /** The icon registered as [name] with [LevelEngine.addIcon] or [LevelEngine.addSvgIcon]. */
    data class Named(val name: String) : MarkerIcon

    /** [bitmap], at [pixelRatio] bitmap pixels per dp (the bitmap's density by default). [sdf]: see [LevelEngine.addIcon]. */
    class Image(val bitmap: Bitmap, val pixelRatio: Float? = null, val sdf: Boolean = false) : MarkerIcon

    /** SVG path data, drawn at the screen's exact density. */
    class Vector(val icon: VectorIcon, val sdf: Boolean = false) : MarkerIcon
}

/** A composable rendered to an icon by [rememberMarkerIcon]: its name is set once it has been drawn. */
internal class ComposedIcon(val name: String) : MarkerIcon {
    var ready by mutableStateOf(false)
}

/** The flags `mapAddMarker` takes. */
private fun markerFlags(
    rotateWithMap: Boolean,
    visible: Boolean,
    blocksLabels: Boolean,
    collides: Boolean,
    clickable: Boolean,
): Int = (if (rotateWithMap) 1 else 0) or (if (visible) 2 else 0) or (if (blocksLabels) 4 else 0) or
    (if (collides) 8 else 0) or (if (clickable) 16 else 0)

/** The name of the engine icon showing [icon], registering it while this composable uses it; null until it's ready. */
@Composable
private fun LevelMapScope.iconName(icon: MarkerIcon): String? {
    val name = when (icon) {
        is MarkerIcon.Named -> icon.name
        is ComposedIcon -> icon.name.takeIf { icon.ready }
        is MarkerIcon.Image, is MarkerIcon.Vector -> remember(icon) {
            engine.acquireIcon(icon) { name ->
                when (icon) {
                    is MarkerIcon.Image -> if (icon.pixelRatio != null) {
                        engine.addIcon(name, icon.bitmap, icon.pixelRatio, icon.sdf)
                    } else {
                        engine.addIcon(name, icon.bitmap, sdf = icon.sdf)
                    }
                    is MarkerIcon.Vector -> engine.addIcon(name, icon.icon, icon.sdf)
                }
            }
        }
    }
    if (icon is MarkerIcon.Image || icon is MarkerIcon.Vector) {
        DisposableEffect(icon) { onDispose { engine.releaseIcon(icon) } }
    }
    return name
}

/**
 * An icon marker at [position]: the engine draws [icon] in the map's own frame, above every label, so it never lags
 * behind the map, and hundreds cost almost nothing.
 *
 * [anchor] is the point of the icon on [position], as fractions of its size from the top-left (`Offset(0.5f, 1f)` is
 * the bottom centre, a pin's tip); [offset] moves it on screen after that. [rotation] turns it clockwise around the
 * position: from the top of the screen, or from north when [rotateWithMap]. [tint] colours SDF icons. Markers with a
 * higher [zIndex] draw on top.
 *
 * Labels keep clear of it unless [blocksLabels] is false. With a [collisionPriority], it hides (fading out) where it
 * would overlap a marker with a higher one, which declutters crowded markers. [onClick] makes it take taps (which then
 * aren't map clicks).
 */
@Composable
fun LevelMapScope.Marker(
    position: LngLat,
    icon: MarkerIcon,
    anchor: Offset = Offset(0.5f, 0.5f),
    offset: DpOffset = DpOffset.Zero,
    rotation: Float = 0f,
    rotateWithMap: Boolean = false,
    zIndex: Int = 0,
    alpha: Float = 1f,
    visible: Boolean = true,
    scale: Float = 1f,
    tint: Color = Color.Black,
    blocksLabels: Boolean = true,
    collisionPriority: Float? = null,
    onClick: (() -> Unit)? = null,
) {
    val name = iconName(icon)
    val id = remember { LongArray(1) }
    val click by rememberUpdatedState(onClick)
    DisposableEffect(this) {
        onDispose {
            if (id[0] != 0L) {
                Native.mapRemoveMarker(handle, id[0])
                clicks.remove(id[0])
            }
        }
    }
    SideEffect {
        val floats = floatArrayOf(
            scale, tint.red, tint.green, tint.blue, tint.alpha, 0f, 0f, anchor.x, anchor.y,
            offset.x.value, offset.y.value, rotation, alpha, collisionPriority ?: 0f,
        )
        val flags = markerFlags(rotateWithMap, visible, blocksLabels, collisionPriority != null, onClick != null)
        val ints = intArrayOf(zIndex, flags)
        // An icon not rendered yet is a name nothing is registered under: not drawn, and taking no room.
        val iconName = name ?: ""
        if (id[0] == 0L) {
            id[0] = Native.mapAddMarker(handle, 0, position.lng, position.lat, iconName, floats, ints)
        } else {
            Native.mapUpdateMarker(handle, id[0], 0, position.lng, position.lat, iconName, floats, ints)
        }
        clicks[id[0]] = { click?.invoke() }
    }
}

/**
 * A live composable on the map at [position]: any UI, with its own state, animation, touch handling and semantics.
 * The map places it every frame, with the same camera it draws that frame with, so it moves with the map.
 *
 * [anchor], [offset], [rotation], [rotateWithMap], [zIndex], [blocksLabels] and [collisionPriority] work as for
 * [Marker], with the composable's measured size. Touches the content handles (a click, a drag it consumes) are its
 * own; a drag that starts on it and that it doesn't consume pans the map.
 */
@Composable
fun LevelMapScope.MarkerView(
    position: LngLat,
    anchor: Offset = Offset(0.5f, 0.5f),
    offset: DpOffset = DpOffset.Zero,
    rotation: Float = 0f,
    rotateWithMap: Boolean = false,
    zIndex: Int = 0,
    visible: Boolean = true,
    blocksLabels: Boolean = true,
    collisionPriority: Float? = null,
    content: @Composable () -> Unit,
) {
    val id = remember { LongArray(1) }
    val place = remember { ViewPlace() }
    var size by remember { mutableStateOf(IntSize.Zero) }
    DisposableEffect(this) {
        onDispose {
            if (id[0] != 0L) {
                Native.mapRemoveMarker(handle, id[0])
                views.remove(id[0])
            }
        }
    }
    // Read here, not in the side effect, so a new size recomposes this and reaches the engine.
    val measured = size
    SideEffect {
        val floats = floatArrayOf(
            1f, 0f, 0f, 0f, 1f, measured.width / density, measured.height / density, anchor.x, anchor.y,
            offset.x.value, offset.y.value, rotation, 1f, collisionPriority ?: 0f,
        )
        val flags = markerFlags(rotateWithMap, visible, blocksLabels, collisionPriority != null, false)
        val ints = intArrayOf(zIndex, flags)
        if (id[0] == 0L) {
            id[0] = Native.mapAddMarker(handle, 1, position.lng, position.lat, null, floats, ints)
            views[id[0]] = place
        } else {
            Native.mapUpdateMarker(handle, id[0], 1, position.lng, position.lat, null, floats, ints)
        }
        place.sized = measured != IntSize.Zero
        bump()
    }
    Box(
        Modifier
            .layout { measurable, _ ->
                // At its own size, wherever the map says; the engine hears of the size (for anchors and collisions).
                val placeable = measurable.measure(Constraints())
                val measured = IntSize(placeable.width, placeable.height)
                if (measured != size) size = measured
                layout(placeable.width, placeable.height) {
                    if (place.alpha > 0f) {
                        val x = (place.x * density).roundToInt()
                        val y = (place.y * density).roundToInt()
                        placeable.placeWithLayer(x, y, zIndex.toFloat()) {
                            alpha = place.alpha
                            rotationZ = place.rotation
                            // Turning around the marker's position.
                            val (w, h) = placeable.width.toFloat() to placeable.height.toFloat()
                            transformOrigin = TransformOrigin(
                                if (w > 0f) (anchor.x * w - offset.x.toPx()) / w else 0.5f,
                                if (h > 0f) (anchor.y * h - offset.y.toPx()) / h else 0.5f,
                            )
                        }
                    }
                }
            },
    ) { content() }
}

/**
 * [content] rendered to a marker icon: any composable (a badge, an avatar, a price tag) drawn once and then shown by
 * the engine like any icon, as crisp as the screen. It's rendered again when [keys] change. For UI that animates or
 * takes touches itself, use a [MarkerView].
 */
@Composable
fun LevelMapScope.rememberMarkerIcon(vararg keys: Any?, content: @Composable () -> Unit): MarkerIcon {
    val icon = remember { ComposedIcon(engine.newIconName()) }
    val layer = rememberGraphicsLayer()
    val density = LocalDensity.current.density
    // Laid out at its own size just outside the map (where it can't be seen or touched), and recorded into the layer
    // instead of drawn.
    Box(
        Modifier
            .layout { measurable, _ ->
                val placeable = measurable.measure(Constraints())
                layout(placeable.width, placeable.height) { placeable.place(-placeable.width - 1, -placeable.height - 1) }
            }
            .drawWithContent { layer.record { this@drawWithContent.drawContent() } },
    ) { content() }
    LaunchedEffect(layer, *keys) {
        // Two frames: the content is composed, laid out and drawn into the layer.
        withFrameNanos {}
        withFrameNanos {}
        val image = layer.toImageBitmap()
        if (image.width > 0 && image.height > 0) {
            engine.addIcon(icon.name, image.asAndroidBitmap(), density)
            icon.ready = true
        }
    }
    DisposableEffect(icon) { onDispose { engine.removeIcon(icon.name) } }
    return icon
}
