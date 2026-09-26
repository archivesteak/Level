package com.monogon.level.internal

import android.view.InputDevice
import android.view.MotionEvent
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.pointer.PointerEvent
import androidx.compose.ui.input.pointer.PointerEventType
import androidx.compose.ui.input.pointer.PointerInputChange
import androidx.compose.ui.input.pointer.PointerType
import androidx.compose.ui.input.pointer.changedToDown
import androidx.compose.ui.input.pointer.changedToDownIgnoreConsumed
import androidx.compose.ui.input.pointer.changedToUpIgnoreConsumed
import androidx.compose.ui.input.pointer.pointerInput
import kotlin.math.min

private const val DOWN = 0
private const val POINTER_DOWN = 1
private const val MOVE = 2
private const val POINTER_UP = 3
private const val UP = 4
private const val CANCEL = 5

/** Zoom levels per mouse wheel notch. */
private const val WHEEL_NOTCH_ZOOM = 0.5

/** What the map's input needs to hand touches to captured marker views. */
internal interface MarkerTargets {
    /** The captured view marker [id] shows, if it shows one. */
    fun capture(id: Long): MarkerCapture?

    /** Whether marker [id] is a clickable icon marker: the engine takes its taps. */
    fun clickable(id: Long): Boolean
}

/**
 * Hands the map's pointer input to the engine's gesture recogniser, as the `MotionEvent` stream it was built from:
 * every pointer that's down, with ids, batched history and uptime timestamps. The engine does all gesture work, so
 * pans, pinches, rotation, double taps and flings behave exactly as on every other platform.
 *
 * Marker views the engine draws ([MarkerCapture]) get touches through here: a first finger on one whose content takes
 * it goes to the view, and the map's events wait while the view decides. A tap, or a drag the view claims (it asks
 * its parent not to intercept, as scrolling and dragging content does), is the view's alone; a drag past the touch slop
 * that it doesn't claim, or a second finger, is the map's: the view gets a cancel and the map every event from the
 * first touch on, so the pan starts where the finger went down.
 *
 * It sits on the box holding the map and its composables on top, which see touches first. A gesture one of those takes
 * is its own: a lift it consumed (a click) or a move it consumed (its own drag) cancels the gesture for the map, so a
 * tap on it isn't also a tap on the map. Presses always reach the map, so a drag that starts on it and that it doesn't
 * take pans the map. [onInput] hears of every event.
 */
internal fun Modifier.levelInput(
    map: () -> Long,
    density: () -> Float,
    targets: MarkerTargets,
    onInput: () -> Unit,
): Modifier = pointerInput(targets) {
    val down = LinkedHashMap<Long, Offset>()
    // The map's events while a marker view decides.
    val held = ArrayList<MapTouch>()
    val views = ViewTouches(targets, viewConfiguration.touchSlop)
    try {
        awaitPointerEventScope {
            // A composable on top took the gesture: the map ignores it until every finger is up.
            var taken = false
            while (true) {
                val event = awaitPointerEvent()
                val handle = map()
                if (handle == 0L) continue
                val scale = density()
                if (event.type == PointerEventType.Scroll) {
                    onInput()
                    scroll(handle, event, scale)
                    continue
                }
                // A mouse hovering moves nothing.
                if (event.changes.none { it.pressed || it.previousPressed }) continue
                onInput()
                if (views.idle && down.isEmpty() && !taken) views.begin(handle, event, scale)
                if (!views.idle) {
                    if (views.deciding) touches(handle, event, down, scale) { held += it }
                    when (views.forward(handle, event, scale)) {
                        ViewTouches.Decision.Undecided -> {}
                        // The map's gesture after all: everything so far, then on as usual.
                        ViewTouches.Decision.Released -> {
                            held.forEach { it.send(handle) }
                            held.clear()
                        }
                        // The view's: the map never hears of it.
                        ViewTouches.Decision.Kept -> {
                            held.clear()
                            down.clear()
                        }
                    }
                    event.changes.forEach { it.consume() }
                    continue
                }
                if (!taken && down.isNotEmpty() && takenByView(event, down)) {
                    taken = true
                    MapTouch.of(CANCEL, System.nanoTime(), down.keys.first(), down, scale, null, null).send(handle)
                    down.clear()
                }
                if (taken) {
                    if (event.changes.none { it.pressed }) taken = false
                    continue
                }
                touches(handle, event, down, scale) { it.send(handle) }
            }
        }
    } finally {
        // The gesture was taken away (the map left the screen, or a parent took over).
        views.cancel()
        val handle = map()
        if (down.isNotEmpty() && handle != 0L && held.isEmpty()) {
            MapTouch.of(CANCEL, System.nanoTime(), down.keys.first(), down, density(), null, null).send(handle)
        }
    }
}

/** A composable on the map consumed a move or a lift of a pointer the map follows: the gesture is its own. */
private fun takenByView(event: PointerEvent, down: Map<Long, Offset>): Boolean = event.changes.any { change ->
    down.containsKey(change.id.value) && change.isConsumed && (!change.pressed || change.position != change.previousPosition)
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

/** The map's events for [event]: moves first (one event with every pointer and its history), then new pointers, then lifted ones. */
private fun touches(
    handle: Long,
    event: PointerEvent,
    down: LinkedHashMap<Long, Offset>,
    density: Float,
    sink: (MapTouch) -> Unit,
) {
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
        sink(MapTouch.of(MOVE, nanos(moved[0]), moved[0].id.value, down, density, times, history))
    }
    for (change in event.changes) {
        if (change.changedToDownIgnoreConsumed()) {
            down[change.id.value] = change.position
            val kind = if (down.size == 1) DOWN else POINTER_DOWN
            sink(MapTouch.of(kind, nanos(change), change.id.value, down, density, null, null))
        }
    }
    for (change in event.changes) {
        if (change.changedToUpIgnoreConsumed() && down.containsKey(change.id.value)) {
            down[change.id.value] = change.position
            val kind = if (down.size == 1) UP else POINTER_UP
            sink(MapTouch.of(kind, nanos(change), change.id.value, down, density, null, null))
            down.remove(change.id.value)
        }
    }
    event.changes.forEach { it.consume() }
}

private fun nanos(change: PointerInputChange): Long = change.uptimeMillis * 1_000_000

/** A touch event for the map (see `Native.mapTouch`). */
private class MapTouch(
    val kind: Int,
    val timeNs: Long,
    val actionId: Int,
    val ids: IntArray,
    val xy: FloatArray,
    val historyTimes: LongArray?,
    val historyXy: FloatArray?,
) {
    fun send(handle: Long) = Native.mapTouch(handle, kind, timeNs, actionId, ids, xy, historyTimes, historyXy)

    companion object {
        /** An event of [kind] with every pointer [down] (px) in dp. */
        fun of(
            kind: Int,
            timeNs: Long,
            actionId: Long,
            down: Map<Long, Offset>,
            density: Float,
            historyTimes: LongArray?,
            historyXy: FloatArray?,
        ): MapTouch {
            val ids = IntArray(down.size)
            val xy = FloatArray(down.size * 2)
            var i = 0
            for ((id, position) in down) {
                ids[i] = id.toInt()
                xy[2 * i] = position.x / density
                xy[2 * i + 1] = position.y / density
                i++
            }
            return MapTouch(kind, timeNs, actionId.toInt(), ids, xy, historyTimes, historyXy)
        }
    }
}

/**
 * A gesture handed to a captured marker view: the events it would get if it were on screen where its marker is, as
 * `MotionEvent`s in its own coordinates (turned back if the marker is turned), and whether the gesture turns out to be
 * the view's or the map's.
 */
private class ViewTouches(private val targets: MarkerTargets, private val slop: Float) {
    enum class Decision {
        /** The view may still take the gesture or let it go. */
        Undecided,

        /** The view let the gesture go (or lost its marker): it's the map's. */
        Released,

        /** The gesture is the view's (a drag it claimed, or a tap that ended). */
        Kept,
    }

    /** A pointer down: its `MotionEvent` id, tool, and where it is on the map (px). */
    private class Pointer(val id: Int, val tool: Int, var position: Offset)

    private var capture: MarkerCapture? = null
    private var marker = 0L
    private var owned = false
    private var downTime = 0L
    private var start = Offset.Zero
    private var density = 1f
    private val pointers = LinkedHashMap<Long, Pointer>()
    private val ids = LongArray(16)
    private val local = FloatArray(2)

    /** No gesture is with a view. */
    val idle: Boolean get() = capture == null

    /** A view has the gesture and hasn't decided yet. */
    val deciding: Boolean get() = capture != null && !owned

    /** A first finger down: the topmost captured view under it whose content takes it gets the gesture. */
    fun begin(handle: Long, event: PointerEvent, density: Float) {
        // Not one a composable on top already took.
        val change = event.changes.firstOrNull { it.changedToDown() } ?: return
        this.density = density
        val x = change.position.x / density.toDouble()
        val y = change.position.y / density.toDouble()
        val count = min(Native.mapMarkersAt(handle, x, y, ids), ids.size)
        for (i in 0 until count) {
            val id = ids[i]
            val capture = targets.capture(id)
            if (capture == null) {
                // A clickable icon marker on top takes the tap (the engine reports it); others let touches through.
                if (targets.clickable(id)) return
                continue
            }
            pointers.clear()
            pointers[change.id.value] = Pointer(0, tool(change), change.position)
            this.capture = capture
            marker = id
            downTime = change.uptimeMillis
            start = change.position
            capture.claimed = false
            if (dispatch(handle, MotionEvent.ACTION_DOWN, change.uptimeMillis, null) == true) return
            // Nothing in it takes touches there: the next marker down, or the map.
            this.capture = null
        }
        pointers.clear()
    }

    /** [event], to the view; says what the gesture turned out to be. */
    fun forward(handle: Long, event: PointerEvent, density: Float): Decision {
        this.density = density
        val capture = capture ?: return Decision.Kept
        val moved = event.changes.filter {
            it.pressed && it.previousPressed && pointers.containsKey(it.id.value) && it.position != it.previousPosition
        }
        if (moved.isNotEmpty()) {
            dispatch(handle, MotionEvent.ACTION_MOVE, moved[0].uptimeMillis, moved) ?: return lost()
            if (!owned) {
                if (capture.claimed) {
                    owned = true
                } else if (moved.any { (it.position - start).getDistance() > slop }) {
                    return release()
                }
            }
        }
        for (change in event.changes) {
            if (!change.changedToDownIgnoreConsumed() || pointers.containsKey(change.id.value)) continue
            // A second finger is the map's (a pinch), unless the view already took the gesture.
            if (!owned && !capture.claimed) return release()
            val used = pointers.values.map { it.id }.toSet()
            pointers[change.id.value] = Pointer((0..pointers.size).first { it !in used }, tool(change), change.position)
            val index = pointers.keys.indexOf(change.id.value)
            val action = pointerAction(MotionEvent.ACTION_POINTER_DOWN, index)
            dispatch(handle, action, change.uptimeMillis, null) ?: return lost()
        }
        for (change in event.changes) {
            val pointer = pointers[change.id.value] ?: continue
            if (!change.changedToUpIgnoreConsumed()) continue
            pointer.position = change.position
            val action = if (pointers.size == 1) {
                MotionEvent.ACTION_UP
            } else {
                pointerAction(MotionEvent.ACTION_POINTER_UP, pointers.keys.indexOf(change.id.value))
            }
            dispatch(handle, action, change.uptimeMillis, null) ?: return lost()
            pointers.remove(change.id.value)
        }
        if (pointers.isEmpty()) {
            reset()
            return Decision.Kept
        }
        if (!owned && capture.claimed) owned = true
        return if (owned) Decision.Kept else Decision.Undecided
    }

    /** The gesture was taken away: the view gets a cancel. */
    fun cancel() {
        if (capture != null && pointers.isNotEmpty()) dispatchCancel()
        reset()
    }

    /** The view lets the gesture go: it gets a cancel, and the map the gesture. */
    private fun release(): Decision {
        dispatchCancel()
        reset()
        return Decision.Released
    }

    /** The marker isn't shown any more: the view gets a cancel, and an undecided gesture goes to the map. */
    private fun lost(): Decision {
        val wasOwned = owned
        dispatchCancel()
        reset()
        return if (wasOwned) Decision.Kept else Decision.Released
    }

    private fun reset() {
        capture = null
        owned = false
        pointers.clear()
    }

    private fun dispatchCancel() {
        val capture = capture ?: return
        val event = event(MotionEvent.ACTION_CANCEL, android.os.SystemClock.uptimeMillis(), FloatArray(pointers.size * 2))
        capture.view.dispatchTouchEvent(event)
        event.recycle()
    }

    /**
     * Sends the view [action] at [time] with every pointer where it is in the view; a move carries the history of
     * [moved]. Returns what the view's dispatch returned, or null (sending nothing) if the marker isn't shown.
     */
    private fun dispatch(handle: Long, action: Int, time: Long, moved: List<PointerInputChange>?): Boolean? {
        val capture = capture ?: return null
        for (change in moved.orEmpty()) pointers[change.id.value]?.position = change.position
        val samples = moved?.minOf { it.historical.size } ?: 0
        val byId = moved?.associateBy { it.id.value }
        // Every pointer at each older sample, then now, in the view's px.
        val batches = ArrayList<Pair<Long, FloatArray>>(samples + 1)
        for (k in 0..samples) {
            val xy = FloatArray(pointers.size * 2)
            var i = 0
            for ((id, pointer) in pointers) {
                val position = byId?.get(id)?.historical?.getOrNull(k)?.position?.takeIf { k < samples }
                    ?: pointer.position
                val x = position.x / density.toDouble()
                val y = position.y / density.toDouble()
                if (!Native.mapMarkerPoint(handle, marker, x, y, local)) return null
                xy[i++] = local[0] * density
                xy[i++] = local[1] * density
            }
            val sampleTime = if (k < samples) byId!!.values.first().historical[k].uptimeMillis else time
            batches += sampleTime to xy
        }
        val event = event(action, batches[0].first, batches[0].second)
        for (b in 1 until batches.size) event.addBatch(batches[b].first, coords(batches[b].second), 0)
        val taken = capture.view.dispatchTouchEvent(event)
        event.recycle()
        return taken
    }

    private fun event(action: Int, time: Long, xy: FloatArray): MotionEvent {
        val properties = Array(pointers.size) { MotionEvent.PointerProperties() }
        var i = 0
        for (pointer in pointers.values) {
            properties[i].id = pointer.id
            properties[i].toolType = pointer.tool
            i++
        }
        val mouse = pointers.values.any { it.tool == MotionEvent.TOOL_TYPE_MOUSE }
        val source = if (mouse) InputDevice.SOURCE_MOUSE else InputDevice.SOURCE_TOUCHSCREEN
        val masked = action and MotionEvent.ACTION_MASK
        val buttons = if (mouse && masked != MotionEvent.ACTION_UP && masked != MotionEvent.ACTION_CANCEL) {
            MotionEvent.BUTTON_PRIMARY
        } else {
            0
        }
        return MotionEvent.obtain(
            downTime, time, action, pointers.size, properties, coords(xy), 0, buttons, 1f, 1f, 0, 0, source, 0,
        )
    }

    private fun coords(xy: FloatArray): Array<MotionEvent.PointerCoords> = Array(xy.size / 2) { i ->
        MotionEvent.PointerCoords().apply {
            x = xy[2 * i]
            y = xy[2 * i + 1]
            pressure = 1f
            size = 1f
        }
    }

    private fun pointerAction(action: Int, index: Int): Int = action or (index shl MotionEvent.ACTION_POINTER_INDEX_SHIFT)

    private fun tool(change: PointerInputChange): Int = when (change.type) {
        PointerType.Mouse -> MotionEvent.TOOL_TYPE_MOUSE
        PointerType.Stylus -> MotionEvent.TOOL_TYPE_STYLUS
        PointerType.Eraser -> MotionEvent.TOOL_TYPE_ERASER
        else -> MotionEvent.TOOL_TYPE_FINGER
    }
}
