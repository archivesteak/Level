package com.monogon.level.demo

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import com.monogon.level.Camera
import com.monogon.level.CameraMove
import com.monogon.level.GeoJsonSource
import com.monogon.level.Level
import com.monogon.level.LevelAttribution
import com.monogon.level.LevelEngine
import com.monogon.level.LevelMap
import com.monogon.level.LevelMapScope
import com.monogon.level.LngLat
import com.monogon.level.LocationPuck
import com.monogon.level.Marker
import com.monogon.level.MarkerIcon
import com.monogon.level.MarkerView
import com.monogon.level.StaticMap
import com.monogon.level.StyleLayer
import com.monogon.level.UserLocation
import com.monogon.level.VectorIcon
import com.monogon.level.VectorPath
import com.monogon.level.rememberLevelMapState
import com.monogon.level.rememberMarkerIcon
import kotlin.math.cos
import kotlin.math.sin
import kotlinx.coroutines.delay

private val Portland = Camera(LngLat(-122.6765, 45.5231), 13.0)
private val Seattle = Camera(LngLat(-122.3321, 47.6062), 12.0)

/** Light rail stops downtown, as GeoJSON. Their ids name them for feature state. */
private const val STOPS = """{ "type": "FeatureCollection", "features": [
  { "type": "Feature", "id": "pioneer", "properties": { "name": "Pioneer Square" }, "geometry": { "type": "Point", "coordinates": [-122.6790, 45.5189] } },
  { "type": "Feature", "id": "galleria", "properties": { "name": "Galleria" }, "geometry": { "type": "Point", "coordinates": [-122.6812, 45.5220] } },
  { "type": "Feature", "id": "old-town", "properties": { "name": "Old Town" }, "geometry": { "type": "Point", "coordinates": [-122.6734, 45.5245] } },
  { "type": "Feature", "id": "rose-quarter", "properties": { "name": "Rose Quarter" }, "geometry": { "type": "Point", "coordinates": [-122.6668, 45.5306] } },
  { "type": "Feature", "id": "convention", "properties": { "name": "Convention Center" }, "geometry": { "type": "Point", "coordinates": [-122.6628, 45.5287] } }
] }"""

/**
 * The stops as dots. A tapped stop is selected with feature state: it grows and turns blue, fading, with no rebuild.
 * TalkBack reads each visible stop by name (and whether it's selected), where it is.
 */
private const val STOPS_LAYER = """{ "id": "stops", "type": "circle", "source": "stops", "interactive": true,
  "radius": "state.selected ? 11 : 7", "color": "state.selected ? #1971c2 : #e8590c",
  "stroke_width": 2, "stroke_color": "#ffffff",
  "accessibility": { "label": "state.selected ? name + ', stop, selected' : name + ', stop'" } }"""

/** A pin, drawn by the engine from path data: tinted by the app, not by Level. */
private val Pin = MarkerIcon.Vector(
    VectorIcon(
        widthDp = 28f,
        heightDp = 36f,
        viewBox = floatArrayOf(0f, 0f, 28f, 36f),
        paths = listOf(
            VectorPath(
                "M14 35C14 35 2 21 2 13.5A12 12 0 0 1 26 13.5C26 21 14 35 14 35Z",
                fill = 0xFFE4572E.toInt(),
                stroke = 0xFFFFFFFF.toInt(),
                strokeWidth = 2f,
            ),
            VectorPath("M14 9A4.5 4.5 0 1 1 14 18A4.5 4.5 0 1 1 14 9Z", fill = 0xFFFFFFFF.toInt()),
        ),
    ),
)

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        setContent {
            MaterialTheme {
                Box(Modifier.fillMaxSize()) {
                    val state = rememberLevelMapState(Portland)
                    val dropped = remember { mutableStateListOf<LngLat>() }
                    var selected by remember { mutableStateOf<String?>(null) }
                    var blueWater by remember { mutableStateOf(false) }
                    var buildings by remember { mutableStateOf(true) }
                    var stops by remember { mutableStateOf(false) }
                    var selectedStop by remember { mutableStateOf<Any?>(null) }
                    LevelMap(
                        Modifier.fillMaxSize().semantics { contentDescription = "Map of Portland" },
                        state,
                        theme = if (isSystemInDarkTheme()) "dark" else null,
                        onLongClick = { click -> click.point?.let { dropped += it } },
                        // A tap on a place's name selects it (Level Light's place names are interactive); a tap on a
                        // stop selects it through feature state.
                        onClick = { click ->
                            val feature = click.features.firstOrNull()
                            selected = feature?.properties?.get("name") as? String
                            selectedStop?.let { state.removeFeatureState("stops", it) }
                            selectedStop = feature?.takeIf { it.source == "stops" }?.id
                            selectedStop?.let { state.setFeatureState("stops", it, mapOf("selected" to true)) }
                        },
                        // The data credits top-right, clear of the buttons below.
                        attribution = {
                            LevelAttribution(state, Modifier.align(Alignment.TopEnd).safeDrawingPadding().padding(4.dp))
                        },
                    ) {
                        LocationPuck(rememberSimulatedLocation())
                        Places(selected, onSelect = { selected = it })
                        for (point in dropped) {
                            Marker(point, Pin, anchor = Offset(0.5f, 1f), onClick = { dropped -= point })
                        }
                        // GeoJSON drawn by the style, below the labels.
                        if (stops) {
                            GeoJsonSource("stops", STOPS)
                            StyleLayer(STOPS_LAYER, before = "street-names")
                        }
                    }
                    // A still picture of Seattle, drawn once offscreen (no live map behind it): tap it to fly there.
                    StaticMap(
                        Seattle,
                        Modifier.align(Alignment.TopStart).safeDrawingPadding().padding(12.dp).size(128.dp, 96.dp)
                            .clip(RoundedCornerShape(12.dp)).clickable { state.flyTo(Seattle) },
                        theme = if (isSystemInDarkTheme()) "dark" else null,
                        contentDescription = "Seattle. Fly there",
                        placeholder = Color(0xFFE9ECEF),
                    )
                    Column(
                        Modifier.align(Alignment.BottomStart).safeDrawingPadding().padding(12.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            FilledTonalButton(onClick = { state.flyTo(Seattle) }) { Text("Seattle") }
                            FilledTonalButton(onClick = { state.flyTo(Portland) }) { Text("Portland") }
                            FilledTonalButton(
                                onClick = { if (dropped.isNotEmpty()) state.fit(dropped, 48.dp, CameraMove.Ease) },
                            ) { Text("Fit pins") }
                        }
                        // The style, edited at runtime: a paint colour fades, a hidden layer just stops drawing.
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            FilledTonalButton(onClick = {
                                blueWater = !blueWater
                                state.setLayerProperty("water", "color", if (blueWater) "#6fa8dc" else "@water")
                            }) { Text(if (blueWater) "Grey water" else "Blue water") }
                            FilledTonalButton(onClick = {
                                buildings = !buildings
                                state.setLayerProperty("building", "visible", buildings)
                            }) { Text(if (buildings) "Hide buildings" else "Show buildings") }
                            FilledTonalButton(onClick = { stops = !stops }) {
                                Text(if (stops) "Hide stops" else "Stops")
                            }
                        }
                        Text(
                            "Level ${Level.version} · ${selected ?: "tap a place, long-press to drop a pin"}\n" +
                                engineMemory(),
                            Modifier.background(Color.White.copy(alpha = 0.9f), RoundedCornerShape(8.dp))
                                .padding(horizontal = 8.dp, vertical = 4.dp),
                            color = Color(0xFF1B1B1F),
                            style = MaterialTheme.typography.labelMedium,
                        )
                    }
                }
            }
        }
    }
}

/** Places in Portland, each a different kind of marker. */
@Composable
private fun LevelMapScope.Places(selected: String?, onSelect: (String) -> Unit) {
    // A composable as an icon: the engine shows it (drawn again when it changes), labels keep clear of it.
    val tag = rememberMarkerIcon { PriceTag("Powell's", selected == "Powell's") }
    Marker(
        LngLat(-122.6813, 45.5231),
        tag,
        anchor = Offset(0.5f, 1f),
        zIndex = 1,
        onClick = { onSelect("Powell's") },
    )
    // A composable with its own state: it pulses and counts its own taps, and moves exactly with the map.
    MarkerView(LngLat(-122.6600, 45.5260)) {
        var taps by remember { mutableIntStateOf(0) }
        val pulse by rememberInfiniteTransition(label = "pulse").animateFloat(
            initialValue = 0.85f,
            targetValue = 1.15f,
            animationSpec = infiniteRepeatable(tween(900)),
            label = "scale",
        )
        // Room for the pulse: a marker view is drawn within its bounds.
        Box(Modifier.size(52.dp), contentAlignment = Alignment.Center) {
            Box(
                Modifier
                    .size(44.dp)
                    .scale(pulse)
                    .background(Color(0xFF2E86AB), CircleShape)
                    .clickable {
                        taps++
                        onSelect("Live view · tapped $taps×")
                    },
                contentAlignment = Alignment.Center,
            ) { Text("$taps", color = Color.White, style = MaterialTheme.typography.labelLarge) }
        }
    }
    // Crowded markers that give way to one another by priority as the map zooms out.
    val bridges = listOf(
        "Steel" to LngLat(-122.6690, 45.5275),
        "Burnside" to LngLat(-122.6680, 45.5230),
        "Morrison" to LngLat(-122.6700, 45.5170),
        "Hawthorne" to LngLat(-122.6710, 45.5130),
    )
    for ((index, bridge) in bridges.withIndex()) {
        Marker(
            bridge.second,
            Pin,
            anchor = Offset(0.5f, 1f),
            collisionPriority = (bridges.size - index).toFloat(),
            onClick = { onSelect("${bridge.first} Bridge") },
        )
    }
}

/**
 * A ride round downtown Portland, one fix a second, standing in for the device's location so the demo needs no
 * permission: a circle of 150 m, clockwise, heading along it, the accuracy wandering between 5 and 25 m. The puck
 * glides from fix to fix.
 */
/** What the engine holds, read each second: the soak test watches it. */
@Composable
private fun engineMemory(): String {
    val context = LocalContext.current
    val text by produceState("") {
        val engine = LevelEngine.get(context)
        while (true) {
            val memory = engine.memory
            value = "tiles ${memory.tiles / MB} MB · geometry ${memory.geometry / MB} of ${memory.geometryBuffers / MB} MB"
            delay(1000)
        }
    }
    return text
}

private const val MB = 1024 * 1024

@Composable
private fun rememberSimulatedLocation(): UserLocation {
    var step by remember { mutableIntStateOf(0) }
    LaunchedEffect(Unit) {
        while (true) {
            delay(1000)
            step++
        }
    }
    return remember(step) {
        val angle = step * 3.0
        val radians = Math.toRadians(angle)
        val metresPerDegree = 111_320.0
        val centre = Portland.center
        val lat = centre.lat + 150.0 * cos(radians) / metresPerDegree
        val lng = centre.lng + 150.0 * sin(radians) / (metresPerDegree * cos(Math.toRadians(centre.lat)))
        UserLocation(LngLat(lng, lat), accuracy = 15.0 + 10.0 * sin(step / 5.0), heading = angle + 90.0)
    }
}

@Composable
private fun PriceTag(text: String, selected: Boolean) {
    val color = if (selected) Color(0xFF1B1B1F) else Color.White
    Box(
        Modifier
            .background(color, RoundedCornerShape(8.dp))
            .padding(horizontal = 10.dp, vertical = 6.dp),
    ) { Text(text, color = if (selected) Color.White else Color(0xFF1B1B1F), style = MaterialTheme.typography.labelLarge) }
}
