package com.monogon.level

import androidx.compose.foundation.AndroidExternalSurface
import androidx.compose.foundation.AndroidExternalSurfaceZOrder
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.isSpecified
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import com.monogon.level.internal.Native
import com.monogon.level.internal.levelInput

/**
 * A Level map. It draws on its own SurfaceView layer (lowest latency); Compose content placed on top of it draws
 * above the map as usual. Touches (and mouse wheels) move it; [state] reads and moves its camera from code.
 *
 * [background] overrides the style's background colour when specified.
 */
@Composable
fun LevelMap(
    modifier: Modifier = Modifier,
    state: LevelMapState = rememberLevelMapState(),
    style: LevelStyle = LevelStyle.Light,
    background: Color = Color.Unspecified,
) {
    val context = LocalContext.current
    val density by rememberUpdatedState(LocalDensity.current.density)
    val engine = remember { LevelEngine.get(context) }
    val map = remember(engine) {
        val c = state.initialCamera
        Native.mapNew(engine.handle, c.center.lng, c.center.lat, c.zoom, c.bearing, c.pitch)
    }
    DisposableEffect(map, state) {
        state.handle = map
        onDispose {
            state.handle = 0L
            Native.mapFree(map)
        }
    }
    DisposableEffect(map, style) {
        Native.mapSetStyleBuiltin(map, style.id)
        onDispose { }
    }
    DisposableEffect(map, background) {
        if (background.isSpecified) Native.mapSetBackground(map, background.toArgb())
        onDispose { }
    }
    AndroidExternalSurface(
        modifier = modifier.levelInput(map = { state.handle }, density = { density }),
        isOpaque = true,
        zOrder = AndroidExternalSurfaceZOrder.Behind,
    ) {
        onSurface { surface, width, height ->
            Native.mapAttachSurface(map, surface, width, height, density)
            surface.onChanged { newWidth, newHeight -> Native.mapResize(map, newWidth, newHeight, density) }
            surface.onDestroyed { Native.mapDetachSurface(map) }
        }
    }
}
