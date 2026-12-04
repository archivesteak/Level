package com.monogon.level

import android.os.Build
import android.util.Log
import android.view.SurfaceControl
import android.view.View
import android.view.ViewGroup
import android.view.ViewTreeObserver
import androidx.compose.foundation.AndroidExternalSurface
import androidx.compose.foundation.AndroidExternalSurfaceZOrder
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.padding
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.isSpecified
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.unit.DpOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import com.monogon.level.internal.MarkerLayer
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

/**
 * A tap or long press on the map: where on screen ([position], dp from the map's top-left) and on the map ([point],
 * null above the horizon), and the [features] there of the style's `interactive` layers, topmost first.
 */
data class MapClick(val position: DpOffset, val point: LngLat?, val features: List<MapFeature> = emptyList())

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
 * [attribution] credits the map's data, as its licences usually require: by default a [LevelAttribution] button in the
 * bottom-start corner, inside [contentPadding]. Pass your own to place or style it differently (it's drawn in a box
 * the size of the map less [contentPadding]), or `{}` if the app shows [LevelMapState.attributions] elsewhere.
 *
 * Features of layers with an `accessibility` label are offered to TalkBack where they are, once the map comes to rest;
 * activating one is an [onClick] on it. Give the map itself a `contentDescription` in [modifier].
 *
 * [content] puts the app's own things on the map: [Marker]s, [MarkerView]s and the user's [LocationPuck], and data
 * drawn by the style: [GeoJsonSource]s and [StyleLayer]s. [LevelMapState] edits the style at runtime.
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
    attribution: @Composable BoxScope.() -> Unit = { LevelAttribution(state, Modifier.align(Alignment.BottomStart)) },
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
        val c = state.startCamera
        Native.mapNew(engine.handle, c.center.lng, c.center.lat, c.zoom, c.bearing, c.pitch)
    }
    val layer = remember(context) { MarkerLayer(context) }
    val scope = remember(map, layer) { LevelMapScope(engine, state, map, layer) }
    scope.density = density
    val shown = remember(map) { ShownTheme() }
    DisposableEffect(map, state) {
        state.handle = map
        state.attached(map)
        onDispose {
            // A map that takes the state up later starts here.
            state.refresh()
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
                    // At rest: accessibility finds marker views where their markers are.
                    if (type == "camera_idle") scope.placeViews()
                }
                // A host-paced map needs a frame (tiles arrived, a fade runs): the view loop draws it.
                "frame_wanted" -> scope.bump()
                "click" -> currentOnClick?.invoke(mapClick(event))
                "long_press" -> currentOnLongClick?.invoke(mapClick(event))
                "marker_click" -> scope.clicks[event.getLong("marker")]?.invoke()
                // Bad GeoJSON data, or data for a source the style doesn't have.
                "source_error" -> Log.w("Level", "source ${event.optString("source")}: ${event.optString("message")}")
                "attributions_changed" -> state.onAttributions(event.optJSONArray("attributions"))
                "accessible_features" -> state.onAccessibleFeatures(event.optJSONArray("features"))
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
            // Style edits apply to it from now on.
            state.styleShown(map)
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
    // View markers follow the map, frame by frame, and reach the screen with it.
    val view = LocalView.current
    val driver = remember(scope, view) { FrameDriver(scope, view) }
    DisposableEffect(driver) {
        view.viewTreeObserver.addOnPreDrawListener(driver)
        onDispose {
            view.viewTreeObserver.removeOnPreDrawListener(driver)
            driver.dispose()
        }
    }
    LaunchedEffect(driver) { followViews(scope, driver) }

    // Touches go to the map unless markers take them (see `levelInput`).
    val input = Modifier.levelInput(map = { state.handle }, density = { density }, scope.targets, onInput = scope::bump)
    Box(modifier.then(input)) {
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
        // Marker views' composables: laid out and drawn into the engine's icons, not shown here.
        AndroidView(
            factory = { layer.apply { (parent as? ViewGroup)?.removeView(this) } },
            modifier = Modifier.matchParentSize(),
        )
        AccessibleFeatureNodes(state, currentOnClick)
        scope.content()
        Box(Modifier.matchParentSize().padding(contentPadding)) { attribution() }
    }
}

private fun mapClick(event: JSONObject): MapClick {
    val position = DpOffset(event.getDouble("x").toFloat().dp, event.getDouble("y").toFloat().dp)
    val point = if (event.has("lng")) LngLat(event.getDouble("lng"), event.getDouble("lat")) else null
    return MapClick(position, point, mapFeatures(event.optJSONArray("features")))
}

/**
 * Moves the view markers every frame something may move them, while nothing changes it waits, drawing no frames.
 *
 * Each frame lays the views out for the frame's time (Choreographer's), the time the map draws its frame for. That
 * alone isn't enough: the map is on its own surface, which the compositor may show a frame before or after the UI.
 * So while views are on the map (and the device can, Android 14+ on Vulkan) the UI drives the map's frames and hands
 * each to the compositor in the same transaction as the UI frame that moves the views ([FrameDriver]): both reach
 * the screen together, every frame.
 */
private suspend fun followViews(scope: LevelMapScope, driver: FrameDriver) {
    var quiet = 0
    while (true) {
        val seen = scope.activity
        driver.updatePacing()
        if (scope.views.isEmpty()) {
            snapshotFlow { scope.activity }.first { it != seen }
            continue
        }
        var moved = false
        withFrameNanos { frameTime -> moved = driver.frame(frameTime) }
        // Two quiet frames in a row (an animation's first frame may not move yet): nothing moves, so wait.
        val busy = moved || driver.mapWantsMore || scope.activity != seen || scope.state.isMoving
        quiet = if (busy) 0 else quiet + 1
        if (quiet >= 2) {
            val last = scope.activity
            snapshotFlow { scope.activity }.first { it != last }
            quiet = 0
        }
    }
}

/**
 * A map's frames and its view markers, one UI frame at a time (see [followViews]).
 *
 * While host-paced, [frame] starts the map's frame for the UI frame's time (the engine draws it on its own thread
 * while Compose lays out and draws), and just before the UI frame is drawn [onPreDraw] waits for it and adds it to
 * that frame's transaction ([android.view.AttachedSurfaceControl.applyTransactionOnDraw]).
 */
private class FrameDriver(private val scope: LevelMapScope, private val view: View) : ViewTreeObserver.OnPreDrawListener {
    private val transaction = if (Build.VERSION.SDK_INT >= 34) SurfaceControl.Transaction() else null
    private var hostPaced = false
    private var begun = false
    private var ids = LongArray(16)
    private var values = FloatArray(64)

    /** The map wanted another frame when its last frame was done (it's moving or loading). */
    var mapWantsMore = false
        private set

    /** The UI drives the map's frames while views are on it, where the map can show frames with the UI's. */
    fun updatePacing() {
        val sync = Build.VERSION.SDK_INT >= 34 && transaction != null && scope.views.isNotEmpty() &&
            view.rootSurfaceControl != null && Native.mapCanSync(scope.handle)
        if (sync != hostPaced) {
            hostPaced = sync
            mapWantsMore = sync
            Native.mapSetHostPaced(scope.handle, sync)
        }
    }

    /** The frame at [frameTime]: the map's (when host-paced) and the views' places. Returns whether a view moved. */
    fun frame(frameTime: Long): Boolean {
        updatePacing()
        if (hostPaced && Native.mapBeginHostFrame(scope.handle, frameTime, transaction!!)) {
            begun = true
            // The UI draws a frame now, so the map's goes with it.
            view.invalidate()
        }
        var count = Native.mapMarkerLayout(scope.handle, frameTime, ids, values)
        if (count > ids.size) {
            ids = LongArray(count * 2)
            values = FloatArray(count * 8)
            count = Native.mapMarkerLayout(scope.handle, frameTime, ids, values)
        }
        var moved = false
        for (i in 0 until count) {
            val place = scope.views[ids[i]] ?: continue
            moved = place.set(values[4 * i], values[4 * i + 1], values[4 * i + 2], values[4 * i + 3]) || moved
        }
        return moved
    }

    override fun onPreDraw(): Boolean {
        finishMapFrame()
        return true
    }

    /** Adds the map's frame, once drawn, to the UI frame about to be drawn. */
    private fun finishMapFrame() {
        if (!begun) return
        begun = false
        val flags = Native.mapFinishHostFrame(scope.handle)
        mapWantsMore = flags and 2 != 0
        val transaction = transaction ?: return
        if (flags and 1 != 0 && Build.VERSION.SDK_INT >= 34) {
            val root = view.rootSurfaceControl
            // Not drawing (say, detached): shown at once rather than never.
            if (root == null || !root.applyTransactionOnDraw(transaction)) transaction.apply()
        }
    }

    /** Hands the map's frames back to the engine. */
    fun dispose() {
        finishMapFrame()
        if (hostPaced) {
            hostPaced = false
            Native.mapSetHostPaced(scope.handle, false)
        }
    }
}

/** The theme the native map shows. */
private class ShownTheme {
    var theme: String? = null
}
