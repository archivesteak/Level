package com.monogon.level

import android.util.Log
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
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import com.monogon.level.internal.Native
import com.monogon.level.internal.levelInput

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
 */
@Composable
fun LevelMap(
    modifier: Modifier = Modifier,
    state: LevelMapState = rememberLevelMapState(),
    style: LevelStyle = LevelStyle.Light,
    theme: String? = null,
    language: String? = LocalConfiguration.current.locales[0].toLanguageTag(),
    background: Color = Color.Unspecified,
    onStyleError: (String) -> Unit = { Log.e("Level", "style not shown:\n$it") },
) {
    val context = LocalContext.current
    val density by rememberUpdatedState(LocalDensity.current.density)
    val currentTheme by rememberUpdatedState(theme)
    val currentOnStyleError by rememberUpdatedState(onStyleError)
    val engine = remember { LevelEngine.get(context) }
    val map = remember(engine) {
        val c = state.initialCamera
        Native.mapNew(engine.handle, c.center.lng, c.center.lat, c.zoom, c.bearing, c.pitch)
    }
    val shown = remember(map) { ShownTheme() }
    DisposableEffect(map, state) {
        state.handle = map
        onDispose {
            state.handle = 0L
            Native.mapFree(map)
        }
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

/** The theme the native map shows. */
private class ShownTheme {
    var theme: String? = null
}
