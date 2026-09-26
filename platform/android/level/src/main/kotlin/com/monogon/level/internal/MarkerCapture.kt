package com.monogon.level.internal

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.HardwareRenderer
import android.graphics.Rect
import android.graphics.RenderNode
import android.os.Build
import android.util.Log
import android.view.Choreographer
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.ViewParent
import androidx.annotation.RequiresApi
import androidx.compose.ui.platform.ComposeView
import androidx.core.graphics.createBitmap
import com.monogon.level.LevelEngine
import java.nio.ByteBuffer
import kotlin.math.ceil
import kotlin.math.max
import kotlin.math.min

/** How long a captured view keeps its surface (and the buffers behind it) after its last change. */
private const val IDLE_MS = 2000L

/**
 * The composables of captured marker views and icons ([MarkerCapture]): composed, laid out and drawn as usual, but not
 * on screen here. Each is drawn into its own surface whenever it changes, and the engine shows that as an icon, in the
 * map's own frames.
 *
 * It covers the map, so accessibility finds each marker view where the marker is ([MarkerCapture.place]). It draws
 * nothing, and takes no touches: the map's input hands them to the views (see `levelInput`).
 */
internal class MarkerLayer(context: Context) : ViewGroup(context) {
    init {
        setWillNotDraw(true)
    }

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val unspecified = MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED)
        for (i in 0 until childCount) getChildAt(i).measure(unspecified, unspecified)
        setMeasuredDimension(MeasureSpec.getSize(widthMeasureSpec), MeasureSpec.getSize(heightMeasureSpec))
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        for (i in 0 until childCount) {
            val child = getChildAt(i)
            child.layout(0, 0, child.measuredWidth, child.measuredHeight)
        }
    }

    /** The views are drawn into their own surfaces, never into the window. */
    override fun dispatchDraw(canvas: Canvas) {}

    override fun dispatchTouchEvent(event: MotionEvent): Boolean = false
}

/**
 * One captured composable's view: [MarkerCapture.view] inside, drawn only by its capture. A change inside it schedules a
 * capture instead of a window frame; a drag the content claims ([requestDisallowInterceptTouchEvent]) is noted for the
 * map's input.
 */
// Made in code only, never inflated.
@SuppressLint("ViewConstructor")
internal class MarkerHost(context: Context, private val capture: MarkerCapture) : ViewGroup(context) {
    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val child = getChildAt(0)
        if (child == null) {
            setMeasuredDimension(0, 0)
            return
        }
        val unspecified = MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED)
        child.measure(unspecified, unspecified)
        setMeasuredDimension(child.measuredWidth, child.measuredHeight)
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        getChildAt(0)?.layout(0, 0, right - left, bottom - top)
        capture.laidOut(right - left, bottom - top)
    }

    // The content changed: captured again, and the window, which doesn't show it, isn't asked to redraw.
    @SuppressLint("MissingSuperCall")
    override fun onDescendantInvalidated(child: View, target: View) {
        capture.invalidate()
    }

    // The same without hardware acceleration (and before Android 8).
    @Deprecated("Called only for software rendering")
    override fun invalidateChildInParent(location: IntArray, dirty: Rect): ViewParent? {
        capture.invalidate()
        return null
    }

    override fun requestDisallowInterceptTouchEvent(disallowIntercept: Boolean) {
        if (disallowIntercept) capture.claimed = true
    }
}

/**
 * A composable drawn into the icon [name] whenever it changes: on the GPU straight into the engine's atlas ([gpu],
 * Android 10+ on Vulkan), else on the CPU and uploaded. The engine draws markers showing the icon in the map's own
 * frames, so they move exactly with the map.
 *
 * Its surface is let go of after [IDLE_MS] without changes, so a still marker holds nothing but its icon.
 */
internal class MarkerCapture(
    private val engine: LevelEngine,
    val name: String,
    context: Context,
    gpu: Boolean,
) {
    val view = ComposeView(context)
    val host = MarkerHost(context, this).apply { addView(view) }

    /** The content claimed the touch gesture being handed to it (a drag it handles itself). */
    var claimed = false

    /** The marker showing this view (0 for an icon), and its anchor and offset (dp), for accessibility. */
    var markerId = 0L
    var anchorX = 0.5f
    var anchorY = 0.5f
    var offsetX = 0f
    var offsetY = 0f

    private var width = 0
    private var height = 0
    private var dirty = false
    private var scheduled = false
    private var drawnThisFrame = false
    private var released = false
    private val renderer: Renderer =
        if (gpu && Build.VERSION.SDK_INT >= 29) GpuRenderer(engine, name, host) else CpuRenderer(engine, name, host)
    private val choreographer = Choreographer.getInstance()
    private val drawNow = Runnable { drawIfDirty() }
    private val drawNextFrame = Choreographer.FrameCallback { drawIfDirty() }
    private val nextFrame = Choreographer.FrameCallback { drawnThisFrame = false }
    private val trim = Runnable { renderer.trim() }

    /** The content changed: drawn again after this frame (at most once a frame). */
    fun invalidate() {
        if (released) return
        dirty = true
        if (scheduled) return
        scheduled = true
        if (drawnThisFrame) choreographer.postFrameCallback(drawNextFrame) else host.post(drawNow)
    }

    /** Laid out at [width] × [height] px: drawn again (it may have moved inside, or changed size). */
    fun laidOut(width: Int, height: Int) {
        this.width = width
        this.height = height
        invalidate()
    }

    private fun drawIfDirty() {
        scheduled = false
        if (!dirty || released) return
        // Laid out first (a new size, say): the layout draws it.
        if (host.isLayoutRequested || width <= 0 || height <= 0) return
        dirty = false
        if (!renderer.draw(width, height, host.resources.displayMetrics.density)) return
        drawnThisFrame = true
        choreographer.postFrameCallback(nextFrame)
        host.removeCallbacks(trim)
        host.postDelayed(trim, IDLE_MS)
    }

    /**
     * Where the marker is now, for accessibility: the view is moved (not drawn) there, turned as the marker is, and
     * hidden where the marker is.
     */
    fun place(map: Long, density: Float, out: FloatArray) {
        if (markerId == 0L) return
        if (!Native.mapMarkerPlace(map, markerId, out) || out[5] <= 0f) {
            host.visibility = View.INVISIBLE
            return
        }
        host.visibility = View.VISIBLE
        host.translationX = out[0] * density
        host.translationY = out[1] * density
        host.pivotX = (anchorX * out[2] - offsetX) * density
        host.pivotY = (anchorY * out[3] - offsetY) * density
        host.rotation = out[4]
    }

    /** Stops drawing; the icon stays until the engine removes it. */
    fun release() {
        released = true
        host.removeCallbacks(drawNow)
        host.removeCallbacks(trim)
        choreographer.removeFrameCallback(drawNextFrame)
        choreographer.removeFrameCallback(nextFrame)
        renderer.release()
    }
}

/** Draws a captured view into its icon. */
private interface Renderer {
    /** Draws [host], [width] × [height] px at [density] px per dp, into the icon. Returns whether it was drawn. */
    fun draw(width: Int, height: Int, density: Float): Boolean

    /** Lets go of what it holds between changes. */
    fun trim()

    fun release()
}

/** The scale an icon of [width] × [height] px is drawn at to fit the engine's largest icon: 1 unless it's too large. */
private fun fit(engine: LevelEngine, width: Int, height: Int): Float =
    min(1f, engine.maxIconSide.toFloat() / max(width, height))

/**
 * Draws on the GPU into an icon surface: a [HardwareRenderer] renders the view (with shadows, blurs, anything the UI
 * toolkit draws) into the surface's buffers, and the engine copies each frame into its atlas.
 */
@RequiresApi(29)
private class GpuRenderer(
    private val engine: LevelEngine,
    private val name: String,
    private val host: View,
) : Renderer {
    private val node = RenderNode("level marker")
    private val renderer = HardwareRenderer()
    private var surface = 0L
    private var surfaceWidth = 0
    private var surfaceHeight = 0
    private var hasContent = false

    init {
        renderer.isOpaque = false
        // Light and shadows as a window's: from above the middle of the screen, with Material's shadow strengths.
        val metrics = host.resources.displayMetrics
        renderer.setLightSourceGeometry(0f, -metrics.heightPixels / 2f, 600f * metrics.density, 800f * metrics.density)
        renderer.setLightSourceAlpha(0.039f, 0.19f)
    }

    override fun draw(width: Int, height: Int, density: Float): Boolean {
        val scale = fit(engine, width, height)
        val w = ceil(width * scale).toInt()
        val h = ceil(height * scale).toInt()
        var old = 0L
        if (surface == 0L || w != surfaceWidth || h != surfaceHeight) {
            val next = Native.iconSurfaceNew(engine.handle, name, w, h, density * scale)
            val window = if (next != 0L) Native.iconSurfaceWindow(next) else null
            if (window == null) {
                if (next != 0L) Native.iconSurfaceFree(next)
                Log.w("Level", "marker view $name: no icon surface")
                return false
            }
            old = surface
            surface = next
            surfaceWidth = w
            surfaceHeight = h
            if (!hasContent) {
                renderer.setContentRoot(node)
                hasContent = true
            }
            renderer.setSurface(window)
            // The renderer holds its own reference to the window.
            window.release()
        }
        node.setPosition(0, 0, w, h)
        val canvas = node.beginRecording(w, h)
        try {
            if (scale != 1f) canvas.scale(scale, scale)
            host.draw(canvas)
        } finally {
            node.endRecording()
        }
        // After a new surface, wait until the frame is in it: the renderer is done with the old one, which then goes.
        renderer.createRenderRequest().setWaitForPresent(old != 0L).syncAndDraw()
        if (old != 0L) Native.iconSurfaceFree(old)
        return true
    }

    override fun trim() {
        if (surface != 0L) release()
    }

    override fun release() {
        // Synchronous: the render thread lets go of the surface before it goes. The renderer can start again.
        renderer.destroy()
        hasContent = false
        if (surface != 0L) Native.iconSurfaceFree(surface)
        surface = 0L
    }
}

/** Draws on the CPU into a bitmap and registers it as the icon: where icon surfaces don't work. */
private class CpuRenderer(
    private val engine: LevelEngine,
    private val name: String,
    private val host: View,
) : Renderer {
    private var bitmap: Bitmap? = null
    private var pixels: ByteBuffer? = null

    override fun draw(width: Int, height: Int, density: Float): Boolean {
        val scale = fit(engine, width, height)
        val w = ceil(width * scale).toInt()
        val h = ceil(height * scale).toInt()
        val bitmap = bitmap?.takeIf { it.width == w && it.height == h }
            ?: createBitmap(w, h).also {
                bitmap?.recycle()
                bitmap = it
                pixels = ByteBuffer.allocate(w * h * 4)
            }
        bitmap.eraseColor(0)
        val canvas = Canvas(bitmap)
        if (scale != 1f) canvas.scale(scale, scale)
        host.draw(canvas)
        val error = engine.addIconPixels(name, bitmap, density * scale, pixels!!)
        if (error != null) Log.w("Level", "marker view $name: $error")
        return error == null
    }

    override fun trim() {
        bitmap?.recycle()
        bitmap = null
        pixels = null
    }

    override fun release() = trim()
}
