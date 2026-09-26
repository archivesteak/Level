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
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.scale
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import com.monogon.level.Camera
import com.monogon.level.CameraMove
import com.monogon.level.Level
import com.monogon.level.LevelMap
import com.monogon.level.LevelMapScope
import com.monogon.level.LngLat
import com.monogon.level.Marker
import com.monogon.level.MarkerIcon
import com.monogon.level.MarkerView
import com.monogon.level.VectorIcon
import com.monogon.level.VectorPath
import com.monogon.level.rememberLevelMapState
import com.monogon.level.rememberMarkerIcon

private val Portland = Camera(LngLat(-122.6765, 45.5231), 13.0)
private val Seattle = Camera(LngLat(-122.3321, 47.6062), 12.0)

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
                    LevelMap(
                        Modifier.fillMaxSize(),
                        state,
                        theme = if (isSystemInDarkTheme()) "dark" else null,
                        onLongClick = { click -> click.point?.let { dropped += it } },
                        onClick = { selected = null },
                    ) {
                        Places(selected, onSelect = { selected = it })
                        for (point in dropped) {
                            Marker(point, Pin, anchor = Offset(0.5f, 1f), onClick = { dropped -= point })
                        }
                    }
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
                        Text(
                            "Level ${Level.version} · ${selected ?: "long-press to drop a pin"}",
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

@Composable
private fun PriceTag(text: String, selected: Boolean) {
    val color = if (selected) Color(0xFF1B1B1F) else Color.White
    Box(
        Modifier
            .background(color, RoundedCornerShape(8.dp))
            .padding(horizontal = 10.dp, vertical = 6.dp),
    ) { Text(text, color = if (selected) Color.White else Color(0xFF1B1B1F), style = MaterialTheme.typography.labelLarge) }
}
