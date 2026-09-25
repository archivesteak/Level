package com.monogon.level.internal

import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.pointer.PointerEvent
import androidx.compose.ui.input.pointer.PointerEventType
import androidx.compose.ui.input.pointer.PointerInputChange
import androidx.compose.ui.input.pointer.changedToDownIgnoreConsumed
import androidx.compose.ui.input.pointer.changedToUpIgnoreConsumed
import androidx.compose.ui.input.pointer.pointerInput

private const val DOWN = 0
private const val POINTER_DOWN = 1
private const val MOVE = 2
private const val POINTER_UP = 3
private const val UP = 4
private const val CANCEL = 5

/** Zoom levels per mouse wheel notch. */
private const val WHEEL_NOTCH_ZOOM = 0.5

/**
 * Hands the map's pointer input to the engine's gesture recogniser, as the `MotionEvent` stream it was built from:
 * every pointer that's down, with ids, batched history and uptime timestamps. The engine does all gesture work, so
 * pans, pinches, rotation, double taps and flings behave exactly as on every other platform.
 */
internal fun Modifier.levelInput(map: () -> Long, density: () -> Float): Modifier = pointerInput(Unit) {
    val down = LinkedHashMap<Long, Offset>()
    try {
        awaitPointerEventScope {
            while (true) {
                val event = awaitPointerEvent()
                val handle = map()
                if (handle == 0L) continue
                val scale = density()
                if (event.type == PointerEventType.Scroll) {
                    scroll(handle, event, scale)
                    continue
                }
                touches(handle, event, down, scale)
            }
        }
    } finally {
        // The gesture was taken away (the map left the screen, or a parent took over).
        val handle = map()
        if (down.isNotEmpty() && handle != 0L) {
            send(handle, CANCEL, System.nanoTime(), down.keys.first(), down, density(), null, null)
        }
    }
}

private fun scroll(handle: Long, event: PointerEvent, density: Float) {
    val change = event.changes.firstOrNull() ?: return
    // Down (positive y) zooms out, as on the web.
    val levels = -change.scrollDelta.y * WHEEL_NOTCH_ZOOM
    if (levels != 0.0) {
        Native.mapScrollZoom(
            handle,
            levels,
            (change.position.x / density).toDouble(),
            (change.position.y / density).toDouble(),
            true,
        )
    }
    change.consume()
}

private fun touches(handle: Long, event: PointerEvent, down: LinkedHashMap<Long, Offset>, density: Float) {
    // Moves first (one event with every pointer and its history), then new pointers, then lifted ones.
    val moved = event.changes.filter { it.pressed && it.previousPressed && down.containsKey(it.id.value) }
    if (moved.any { it.position != it.previousPosition }) {
        val samples = moved.minOf { it.historical.size }
        var times: LongArray? = null
        var history: FloatArray? = null
        if (samples > 0) {
            val byId = moved.associateBy { it.id.value }
            times = LongArray(samples) { moved[0].historical[it].uptimeMillis * 1_000_000 }
            history = FloatArray(samples * down.size * 2)
            var i = 0
            for (k in 0 until samples) {
                for ((id, position) in down) {
                    val p = byId[id]?.historical?.get(k)?.position ?: position
                    history[i++] = p.x / density
                    history[i++] = p.y / density
                }
            }
        }
        moved.forEach { down[it.id.value] = it.position }
        send(handle, MOVE, nanos(moved[0]), moved[0].id.value, down, density, times, history)
    }
    for (change in event.changes) {
        if (change.changedToDownIgnoreConsumed()) {
            down[change.id.value] = change.position
            send(handle, if (down.size == 1) DOWN else POINTER_DOWN, nanos(change), change.id.value, down, density, null, null)
        }
    }
    for (change in event.changes) {
        if (change.changedToUpIgnoreConsumed() && down.containsKey(change.id.value)) {
            down[change.id.value] = change.position
            send(handle, if (down.size == 1) UP else POINTER_UP, nanos(change), change.id.value, down, density, null, null)
            down.remove(change.id.value)
        }
    }
    event.changes.forEach { it.consume() }
}

private fun nanos(change: PointerInputChange): Long = change.uptimeMillis * 1_000_000

private fun send(
    handle: Long,
    kind: Int,
    timeNs: Long,
    actionId: Long,
    down: Map<Long, Offset>,
    density: Float,
    historyTimes: LongArray?,
    historyXy: FloatArray?,
) {
    val ids = IntArray(down.size)
    val xy = FloatArray(down.size * 2)
    var i = 0
    for ((id, position) in down) {
        ids[i] = id.toInt()
        xy[2 * i] = position.x / density
        xy[2 * i + 1] = position.y / density
        i++
    }
    Native.mapTouch(handle, kind, timeNs, actionId.toInt(), ids, xy, historyTimes, historyXy)
}
