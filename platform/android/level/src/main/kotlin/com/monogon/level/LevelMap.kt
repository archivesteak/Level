package com.monogon.level

import android.util.Log
import androidx.compose.foundation.AndroidExternalSurface
import androidx.compose.foundation.AndroidExternalSurfaceZOrder
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.isSpecified
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.unit.DpOffset
import androidx.compose.ui.unit.dp
import com.monogon.level.internal.Native
import com.monogon.level.internal.levelInput
import kotlinx.coroutines.flow.first
import org.json.JSONObject

/** Which gestures move the map. Taps and long presses are always reported. */
data class MapGestures(
    val pan: Boolean = true,
    val zoom: Boolean = true,
    val rotate: Boolean = true,
    val pitch: Boolean = false,
    val doubleTapZoom: Boolean = true,
    val twoFingerTapZoom: Boolean = true,
    /** Double tap and drag up or down. */
    val oneFingerZoom: Boolean = true,
) {
    internal val flags: Int
        get() = (if (pan) 1 else 0) or (if (zoom) 2 else 0) or (if (rotate) 4 else 0) or (if (pitch) 8 else 0) or
            (if (doubleTapZoom) 16 else 0) or (if (twoFingerTapZoom) 32 else 0) or (if (oneFingerZoom) 64 else 0)
}

/** A tap or long press on the map: where on screen ([position], dp from the map's top-left) and on the map. */
data class MapClick(val position: DpOffset, val point: LngLat?)

/**
 * A Level map. It draws on its own SurfaceView layer (lowest latency); Compose content placed on top of it draws
 * above the map as usual. Touches (and mouse wheels) move it; [state] reads and moves its camera from code.
 *
 * [theme] picks one of the style's themes (null: its base palette), for example
 * `if (isSystemInDarkTheme()) "dark" else null`. Changing it cross-fades every colour. A style with errors isn't shown:
 * [onStyleError] gets every problem found, and the map keeps its previous style. [background] overrides the style's
 * background colour when specified.
 *
 * Labels show place names in [language] (a BCP 47 tag; the app's language by default) where the map data has them,
 * else in English, else in the local script; null has no preference (English first).
 *
 * [contentPadding] is the space the app's UI covers (a sheet, a toolbar): the camera's centre is the centre of the
 * rest, and fits keep clear of it. [gestures] picks which gestures move the map. [onClick] and [onLongClick] get taps
 * and long presses on the map (a tap waits out the double-tap timeout; taps on markers go to the markers).
 *
 * [content] puts the app's own things on the map: [Marker]s and [MarkerView]s.
 */
@Composable
fun LevelMap(
    modifier: Modifier = Modifier,
    state: LevelMapState = rememberLevelMapState(),
    style: LevelStyle = LevelStyle.Light,
    theme: String? = null,
    language: String? = LocalConfiguration.current.locales[0].toLanguageTag(),
    background: Color = Color.Unspecified,
    contentPadding: PaddingValues = PaddingValues(0.dp),
    gestures: MapGestures = MapGestures(),
    onClick: ((MapClick) -> Unit)? = null,
    onLongClick: ((MapClick) -> Unit)? = null,
    onStyleError: (String) -> Unit = { Log.e("Level", "style not shown:\n$it") },
    content: @Composable LevelMapScope.() -> Unit = {},
) {
    val context = LocalContext.current
    val density by rememberUpdatedState(LocalDensity.current.density)
    val currentTheme by rememberUpdatedState(theme)
    val currentOnStyleError by rememberUpdatedState(onStyleError)
    val currentOnClick by rememberUpdatedState(onClick)
    val currentOnLongClick by rememberUpdatedState(onLongClick)
    val engine = remember { LevelEngine.get(context) }
    val map = remember(engine) {
        val c = state.initialCamera
        Native.mapNew(engine.handle, c.center.lng, c.center.lat, c.zoom, c.bearing, c.pitch)
    }
    val scope = remember(map) { LevelMapScope(engine, state, map) }
    scope.density = density
    val shown = remember(map) { ShownTheme() }
    DisposableEffect(map, state) {
        state.handle = map
        onDispose {
            state.handle = 0L
            Native.mapFree(map)
        }
    }
    // The map's events: the camera, taps, markers.
    DisposableEffect(map) {
        val id = Native.mapId(map)
        engine.listen(id) { event ->
            when (val type = event.getString("type")) {
                "camera_changed", "camera_idle" -> {
                    state.onCameraEvent(type, event.optString("reason"))
                    scope.bump()
                }
                "click" -> currentOnClick?.invoke(mapClick(event))
                "long_press" -> currentOnLongClick?.invoke(mapClick(event))
                "marker_click" -> scope.clicks[event.getLong("marker")]?.invoke()
            }
        }
        onDispose { engine.unlisten(id) }
    }
    // Before the style, so its first tiles are built in the right language.
    DisposableEffect(map, language) {
        Native.mapSetLanguage(map, language)
        onDispose { }
    }
    // A new style starts in the current theme, at once.
    DisposableEffect(map, style) {
        val error = when (style) {
            LevelStyle.Light -> null.also { Native.mapSetStyleBuiltin(map, 0) }
            is LevelStyle.Json -> Native.mapSetStyleJson(map, style.jsonc)
        }
        if (error != null) {
            currentOnStyleError(error)
        } else {
            Native.mapSetTheme(map, currentTheme, false)
            shown.theme = currentTheme
        }
        onDispose { }
    }
    // Theme changes cross-fade.
    DisposableEffect(map, theme) {
        if (theme != shown.theme) {
            Native.mapSetTheme(map, theme, true)
            shown.theme = theme
        }
        onDispose { }
    }
    DisposableEffect(map, background) {
        if (background.isSpecified) Native.mapSetBackground(map, background.toArgb())
        onDispose { }
    }
    val layoutDirection = LocalLayoutDirection.current
    DisposableEffect(map, contentPadding, layoutDirection) {
        Native.mapSetPadding(
            map,
            contentPadding.calculateTopPadding().value.toDouble(),
            contentPadding.calculateRightPadding(layoutDirection).value.toDouble(),
            contentPadding.calculateBottomPadding().value.toDouble(),
            contentPadding.calculateLeftPadding(layoutDirection).value.toDouble(),
        )
        state.refresh()
        scope.bump()
        onDispose { }
    }
    DisposableEffect(map, gestures) {
        Native.mapSetGestures(map, gestures.flags)
        onDispose { }
    }
    // View markers follow the map, frame by frame.
    LaunchedEffect(scope) { followViews(scope) }

    // Touches go to the map unless markers on top take them (see `levelInput`).
    Box(modifier.levelInput(map = { state.handle }, density = { density }, onInput = scope::bump)) {
        AndroidExternalSurface(
            modifier = Modifier.matchParentSize(),
            isOpaque = true,
            zOrder = AndroidExternalSurfaceZOrder.Behind,
        ) {
            onSurface { surface, width, height ->
                Native.mapAttachSurface(map, surface, width, height, density)
                surface.onChanged { newWidth, newHeight -> Native.mapResize(map, newWidth, newHeight, density) }
                surface.onDestroyed { Native.mapDetachSurface(map) }
            }
        }
        scope.content()
    }
}

private fun mapClick(event: JSONObject): MapClick {
    val position = DpOffset(event.getDouble("x").toFloat().dp, event.getDouble("y").toFloat().dp)
    val point = if (event.has("lng")) LngLat(event.getDouble("lng"), event.getDouble("lat")) else null
    return MapClick(position, point)
}

/**
 * Moves the view markers every frame something may move them, asking the engine where they are for the frame's
 * time: Choreographer's frame time, the one the map draws that frame for, so views and map move together. While nothing
 * changes it waits, drawing no frames.
 */
private suspend fun followViews(scope: LevelMapScope) {
    var ids = LongArray(16)
    var values = FloatArray(64)
    var quiet = 0
    while (true) {
        val seen = scope.activity
        if (scope.views.isEmpty()) {
            snapshotFlow { scope.activity }.first { it != seen }
            continue
        }
        var changed = false
        withFrameNanos { frameTime ->
            var count = Native.mapMarkerLayout(scope.handle, frameTime, ids, values)
            if (count > ids.size) {
                ids = LongArray(count * 2)
                values = FloatArray(count * 8)
                count = Native.mapMarkerLayout(scope.handle, frameTime, ids, values)
            }
            for (i in 0 until count) {
                val place = scope.views[ids[i]] ?: continue
                changed = place.set(values[4 * i], values[4 * i + 1], values[4 * i + 2], values[4 * i + 3]) || changed
            }
        }
        // Two quiet frames in a row (an animation's first frame may not move yet): nothing moves, so wait.
        quiet = if (changed || scope.activity != seen || scope.state.isMoving) 0 else quiet + 1
        if (quiet >= 2) {
            val last = scope.activity
            snapshotFlow { scope.activity }.first { it != last }
            quiet = 0
        }
    }
}

/** The theme the native map shows. */
private class ShownTheme {
    var theme: String? = null
}
