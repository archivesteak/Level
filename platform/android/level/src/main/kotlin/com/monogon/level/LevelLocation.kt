package com.monogon.level

import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.colorspace.ColorSpaces
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import com.monogon.level.internal.Native

/**
 * Where the user is, for the [LocationPuck]. [accuracy] is how far off [position] may be, in metres: the radius of the
 * accuracy circle. [heading] is the direction the user faces or moves, in degrees clockwise from true north. Null draws
 * no circle or no heading.
 */
@Immutable
data class UserLocation(val position: LngLat, val accuracy: Double? = null, val heading: Double? = null) {
    /** From a location fix: its horizontal accuracy and its bearing, when it has them. */
    constructor(location: android.location.Location) : this(
        LngLat(location.longitude, location.latitude),
        if (location.hasAccuracy()) location.accuracy.toDouble() else null,
        if (location.hasBearing()) location.bearing.toDouble() else null,
    )
}

/** Level's puck blue. */
private val PuckBlue = Color(0.122f, 0.435f, 0.922f)

/**
 * How the [LocationPuck] looks. The defaults are Level's own puck: a blue dot in a white ring with a soft shadow, a
 * translucent blue accuracy circle, and a blue heading cone that fades out.
 *
 * The dot is [dotRadius] of [dotColor] inside a ring [ringWidth] wide of [ringColor], with a halo of [haloColor]
 * reaching about [haloWidth] past the ring (the ring's disc blurred by a Gaussian of σ = half of it). The accuracy
 * circle lies flat on the map, filled with [accuracyFill] and edged by a line [accuracyStrokeWidth] wide of
 * [accuracyStroke]. The heading cone is [headingSpread] degrees wide and [headingLength] long, [headingColor] at the dot.
 *
 * [dotIcon] replaces the dot, ring and halo: drawn upright, centred on the location. [headingIcon] replaces the cone:
 * centred on the location, turned so that its top points along the heading. SDF icons are tinted by [dotColor] and
 * [headingColor]. An icon that isn't ready yet isn't drawn. Icons compare by identity, so keep them in `remember`.
 */
@Immutable
data class PuckStyle(
    val dotColor: Color = PuckBlue,
    val dotRadius: Dp = 6.dp,
    val ringColor: Color = Color.White,
    val ringWidth: Dp = 2.5.dp,
    val haloColor: Color = Color.Black.copy(alpha = 0.3f),
    val haloWidth: Dp = 4.dp,
    val accuracyFill: Color = PuckBlue.copy(alpha = 0.12f),
    val accuracyStroke: Color = PuckBlue.copy(alpha = 0.4f),
    val accuracyStrokeWidth: Dp = 1.dp,
    val headingColor: Color = PuckBlue.copy(alpha = 0.5f),
    val headingLength: Dp = 48.dp,
    val headingSpread: Float = 60f,
    val dotIcon: MarkerIcon? = null,
    val headingIcon: MarkerIcon? = null,
)

/** The floats `mapSetPuckStyle` takes. */
private fun PuckStyle.floats(): FloatArray {
    val out = FloatArray(30)
    fun color(at: Int, color: Color) {
        val srgb = color.convert(ColorSpaces.Srgb)
        out[at] = srgb.red
        out[at + 1] = srgb.green
        out[at + 2] = srgb.blue
        out[at + 3] = srgb.alpha
    }
    color(0, dotColor)
    out[4] = dotRadius.value
    color(5, ringColor)
    out[9] = ringWidth.value
    color(10, haloColor)
    out[14] = haloWidth.value
    color(15, accuracyFill)
    color(19, accuracyStroke)
    out[23] = accuracyStrokeWidth.value
    color(24, headingColor)
    out[28] = headingLength.value
    out[29] = headingSpread
    return out
}

/** What a [LocationPuck] last told the engine. */
private class SentPuck {
    var location: UserLocation? = null
    var style: PuckStyle? = null
    var dotIcon: String? = null
    var headingIcon: String? = null
}

/**
 * The user's location on the map: Level's puck, drawn by the engine in the map's own frames, above every label and
 * below the [Marker]s. Labels keep clear of its dot. A map shows one puck; null hides it.
 *
 * A new [location] glides there from where the puck is shown, over half a second, carrying its motion on when fixes
 * come faster than that and turning the heading the short way round; without [animated] it jumps. The accuracy circle
 * lies flat on the map and the heading points along the ground when the map is tilted; the dot always faces the
 * screen. [style] sets every colour and size, and can put the app's own icons in place of the dot and the cone.
 *
 * Level doesn't ask for the location: the app gets it (with the permission it needs) and passes it here.
 */
@Composable
fun LevelMapScope.LocationPuck(
    location: UserLocation?,
    style: PuckStyle = PuckStyle(),
    animated: Boolean = true,
) {
    // An icon not rendered yet is a name nothing is registered under: not drawn.
    val dotIcon = style.dotIcon?.let { iconName(it) ?: "" }
    val headingIcon = style.headingIcon?.let { iconName(it) ?: "" }
    val sent = remember(this) { SentPuck() }
    DisposableEffect(this) { onDispose { Native.mapClearLocation(handle) } }
    SideEffect {
        if (style != sent.style || dotIcon != sent.dotIcon || headingIcon != sent.headingIcon) {
            Native.mapSetPuckStyle(handle, style.floats(), dotIcon, headingIcon)
            sent.style = style
            sent.dotIcon = dotIcon
            sent.headingIcon = headingIcon
        }
        if (location != sent.location) {
            if (location == null) {
                Native.mapClearLocation(handle)
            } else {
                val accuracy = location.accuracy ?: Double.NaN
                val heading = location.heading ?: Double.NaN
                Native.mapSetLocation(handle, location.position.lng, location.position.lat, accuracy, heading, animated)
            }
            sent.location = location
        }
    }
}
