package com.monogon.level

import android.graphics.Bitmap
import android.util.Log
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.isSpecified
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import com.monogon.level.internal.Native
import java.nio.ByteBuffer
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray

/**
 * A still picture of a map: drawn offscreen once everything in view has loaded (or after [timeoutMillis], with what
 * had arrived by then) and shown as an image. Far cheaper than a live [LevelMap], and at home in a scrolling page; it
 * doesn't move or take touches. It's drawn again when its size, [camera], [style], [theme] or [language] change.
 *
 * Until the picture is ready the box shows [placeholder] (when specified). [content] goes on top of the picture, for
 * a pin, say; [attribution] credits the map's data as on [LevelMap], by default with a [LevelAttribution] button.
 */
@Composable
fun StaticMap(
    camera: Camera,
    modifier: Modifier = Modifier,
    style: LevelStyle = LevelStyle.Light,
    theme: String? = null,
    language: String? = LocalConfiguration.current.locales[0].toLanguageTag(),
    contentDescription: String? = null,
    placeholder: Color = Color.Unspecified,
    timeoutMillis: Long = 10_000,
    attribution: @Composable BoxScope.(List<String>) -> Unit = {
        LevelAttribution(it, Modifier.align(Alignment.BottomStart))
    },
    content: @Composable BoxScope.() -> Unit = {},
) {
    val context = LocalContext.current
    val engine = remember { LevelEngine.get(context) }
    val density = LocalDensity.current.density
    val described = if (contentDescription == null) modifier else modifier.semantics {
        this.contentDescription = contentDescription
    }
    BoxWithConstraints(described) {
        val width = if (constraints.hasBoundedWidth) constraints.maxWidth else 0
        val height = if (constraints.hasBoundedHeight) constraints.maxHeight else 0
        var picture by remember { mutableStateOf<StaticPicture?>(null) }
        LaunchedEffect(engine, camera, style, theme, language, width, height, density, timeoutMillis) {
            if (width <= 0 || height <= 0) return@LaunchedEffect
            val drawn = withContext(Dispatchers.Default) {
                StaticPicture.draw(engine, camera, style, theme, language, width, height, density, timeoutMillis)
            }
            if (drawn != null) picture = drawn
        }
        if (placeholder.isSpecified) Box(Modifier.matchParentSize().background(placeholder))
        picture?.let { Image(it.image, null, Modifier.matchParentSize(), contentScale = ContentScale.Crop) }
        content()
        picture?.let { attribution(it.attributions) }
    }
}

/** A map drawn once, and what it credits. */
private class StaticPicture(val image: ImageBitmap, val attributions: List<String>) {
    companion object {
        /** Draws a map of [width] × [height] px offscreen. Blocks until it's drawn; null if it can't be. */
        fun draw(
            engine: LevelEngine,
            camera: Camera,
            style: LevelStyle,
            theme: String?,
            language: String?,
            width: Int,
            height: Int,
            density: Float,
            timeoutMillis: Long,
        ): StaticPicture? {
            val c = camera
            val map = Native.mapNew(engine.handle, c.center.lng, c.center.lat, c.zoom, c.bearing, c.pitch)
            try {
                Native.mapSetLanguage(map, language)
                val error = when (style) {
                    LevelStyle.Light -> null.also { Native.mapSetStyleBuiltin(map, 0) }
                    is LevelStyle.Json -> Native.mapSetStyleJson(map, style.jsonc)
                }
                if (error != null) {
                    Log.e("Level", "static map: style not shown:\n$error")
                    return null
                }
                Native.mapSetTheme(map, theme, false)
                Native.mapResize(map, width, height, density)
                val info = IntArray(3)
                val rgba = Native.mapSnapshot(map, timeoutMillis, info) ?: return null
                val bitmap = Bitmap.createBitmap(info[0], info[1], Bitmap.Config.ARGB_8888)
                bitmap.copyPixelsFromBuffer(ByteBuffer.wrap(rgba))
                val credits = JSONArray(Native.mapAttributions(map))
                return StaticPicture(bitmap.asImageBitmap(), List(credits.length()) { credits.getString(it) })
            } finally {
                Native.mapFree(map)
            }
        }
    }
}
