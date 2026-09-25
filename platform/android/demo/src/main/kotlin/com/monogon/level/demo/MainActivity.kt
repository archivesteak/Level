package com.monogon.level.demo

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import com.monogon.level.Camera
import com.monogon.level.Level
import com.monogon.level.LevelMap
import com.monogon.level.LngLat
import com.monogon.level.rememberLevelMapState

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        setContent {
            MaterialTheme {
                Box(Modifier.fillMaxSize()) {
                    val state = rememberLevelMapState(Camera(LngLat(-122.6765, 45.5231), 13.0))
                    LevelMap(Modifier.fillMaxSize(), state, theme = if (isSystemInDarkTheme()) "dark" else null)
                    Text(
                        "Level ${Level.version}",
                        style = MaterialTheme.typography.labelMedium,
                        modifier = Modifier.align(Alignment.BottomStart).safeDrawingPadding().padding(12.dp),
                    )
                }
            }
        }
    }
}
