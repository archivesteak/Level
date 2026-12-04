package com.monogon.level

import android.annotation.SuppressLint
import android.app.ActivityManager
import android.content.ComponentCallbacks2
import android.content.Context
import android.content.res.AssetManager
import android.content.res.Configuration
import android.net.ConnectivityManager
import android.net.Network
import android.graphics.Bitmap
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.DisplayMetrics
import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.monogon.level.internal.Native
import com.monogon.level.internal.TileFetcher
import java.io.File
import java.nio.ByteBuffer
import java.util.IdentityHashMap
import org.json.JSONObject

/**
 * What the map engine holds in memory ([LevelEngine.memory]), in bytes, as of its last frame.
 *
 * @property tiles built tiles across every map: their geometry, data and stateful features. [LevelEngine.tileCacheBytes]
 *   bounds it, beyond the tiles in view.
 * @property geometryBuffers the GPU buffers tile geometry lives in: the geometry, the free room in them and a few spare
 *   buffers.
 * @property geometry the tiles' geometry in those buffers (counted in [tiles] too). Tiles take
 *   `tiles - geometry + geometryBuffers` in all.
 */
data class LevelMemory(val tiles: Long, val geometryBuffers: Long, val geometry: Long)

/**
 * The process-wide map engine: the GPU, worker threads and tile cache every map shares.
 *
 * It's started automatically at app launch (see [LevelInitializer]) so the GPU is warm by the time a map appears. It
 * gives memory back when the system asks ([trim]), and follows the device's network: offline, it doesn't wake up to
 * retry tiles that failed to load, and back online it retries them at once.
 */
class LevelEngine private constructor(context: Context) {
    // The application context (it lives as long as the process), so holding it in the singleton leaks nothing.
    private val context: Context = context.applicationContext
    internal val handle: Long
    private val mainHandler = Handler(Looper.getMainLooper())
    private val drainEvents = Runnable { dispatchEvents() }

    /** The graphics API in use once the GPU is ready ("Vulkan" or "Gl"), for diagnostics. */
    @Volatile var backend: String? = null
        private set

    /**
     * How marker views reach the engine: null until the GPU is ready, then true where they're drawn on the GPU straight
     * into the engine's icons (Android 10+ on Vulkan), false where they're drawn on the CPU and uploaded.
     */
    internal var gpuMarkerViews by mutableStateOf<Boolean?>(null)
        private set

    /** The largest side an icon can have, in px. */
    internal val maxIconSide: Int by lazy { Native.engineMaxIconSide(handle) }

    /**
     * Memory for built tiles across every map, in bytes: tiles in view always stay, and others are kept, least recently
     * used first, up to this. 64 MB by default, 24 MB on low-RAM devices. Lowering it frees tiles at the next frame.
     */
    // Declared before `init`, which sets it on low-RAM devices.
    var tileCacheBytes: Long = DEFAULT_TILE_CACHE_BYTES
        set(value) {
            require(value >= 0) { "tileCacheBytes must not be negative: $value" }
            field = value
            Native.engineSetTileCacheBytes(handle, value)
        }

    init {
        val fetcher = TileFetcher()
        val cacheDir = File(context.cacheDir, "level")
        val backend = BackendPolicy.choose(context, cacheDir)
        handle = Native.engineNew(cacheDir.absolutePath, CACHE_BYTES, backend, fetcher) {
            mainHandler.post(drainEvents)
        }
        fetcher.engine = handle
        val activities = context.getSystemService(ActivityManager::class.java)
        if (activities?.isLowRamDevice == true) tileCacheBytes = LOW_RAM_TILE_CACHE_BYTES
        context.registerComponentCallbacks(object : ComponentCallbacks2 {
            // The app's UI is hidden, or memory runs low while it runs: what no map shows goes. (The levels in
            // between, "running moderate", leave it be.)
            override fun onTrimMemory(level: Int) {
                if (level >= TRIM_RUNNING_LOW) trim()
            }

            override fun onConfigurationChanged(newConfig: Configuration) = Unit

            @Deprecated("Superseded by onTrimMemory, but still called on old Android versions")
            override fun onLowMemory() = trim()
        })
        followNetwork(context)
    }

    /** Tells the engine whether the device has a network (the default one: what the app's fetches use). */
    private fun followNetwork(context: Context) {
        val connectivity = context.getSystemService(ConnectivityManager::class.java) ?: return
        runCatching {
            if (connectivity.activeNetwork == null) Native.engineSetOnline(handle, false)
            connectivity.registerDefaultNetworkCallback(object : ConnectivityManager.NetworkCallback() {
                // The default network now. Switching networks (Wi-Fi to mobile, say) brings the new one, without
                // the old one being lost; only losing the last one leaves the device offline.
                private var current: Network? = null

                override fun onAvailable(network: Network) {
                    current = network
                    Native.engineSetOnline(handle, true)
                }

                override fun onLost(network: Network) {
                    if (network != current) return
                    current = null
                    Native.engineSetOnline(handle, false)
                }
            })
        }.onFailure { Log.w(TAG, "can't follow the network (tiles that fail are retried on a timer): $it") }
    }

    /**
     * Frees what the engine can have again: built tiles no map shows, and GPU buffers left empty. Maps keep what they
     * show, so nothing goes blank; panning then loads tiles again from the disk cache. Level calls this itself when the
     * system asks for memory back (`onTrimMemory`); call it too when the app knows memory is short.
     */
    fun trim() = Native.engineTrim(handle)

    /** What the engine holds in memory now, for diagnostics. */
    val memory: LevelMemory
        get() {
            val out = LongArray(3)
            Native.engineMemory(handle, out)
            return LevelMemory(tiles = out[0], geometryBuffers = out[1], geometry = out[2])
        }

    /**
     * Adds a font file (TrueType or OpenType) for every map, and returns its full name ("Family Style"), which styles
     * name in their `fonts` stacks. A font with the name of one already added, the built-in Noto Sans included,
     * replaces it. Labels already shown are laid out again with it.
     *
     * @throws IllegalArgumentException when the data isn't a font Level can use.
     */
    fun addFont(data: ByteArray): String {
        val (name, error) = Native.engineAddFont(handle, data)
        require(error == null) { error.orEmpty() }
        return checkNotNull(name)
    }

    /** Adds a font file from the app's assets; see [addFont]. */
    fun addFont(assets: AssetManager, path: String): String = addFont(assets.open(path).use { it.readBytes() })

    /** The full names of the fonts styles can use: the built-in Noto Sans Regular, Medium and Bold, then those added. */
    val fonts: List<String> get() = Native.engineFonts(handle).toList()

    /**
     * Registers [bitmap] as the icon [name], replacing any icon of that name, for every map. A style shows it with
     * `"icon": "'name'"` (or an expression picking names per feature). Anything the app can draw into a bitmap works as
     * a marker. Its size in dp is its size in pixels over [pixelRatio], which defaults to the bitmap's density.
     *
     * An [sdf] icon keeps only the bitmap's shape (its alpha), which the style tints with `icon_color` and can outline
     * with a halo.
     *
     * @throws IllegalArgumentException when the bitmap is empty or too large (2046 px a side).
     */
    @JvmOverloads
    fun addIcon(name: String, bitmap: Bitmap, pixelRatio: Float = defaultRatio(bitmap), sdf: Boolean = false) {
        val (width, height) = bitmap.width to bitmap.height
        // Hardware bitmaps live on the GPU: read through a software copy.
        val hardware = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && bitmap.config == Bitmap.Config.HARDWARE
        val readable = if (hardware) bitmap.copy(Bitmap.Config.ARGB_8888, false) else bitmap
        val argb = IntArray(width * height)
        // Straight (not premultiplied) ARGB, whatever the bitmap's config.
        readable.getPixels(argb, 0, width, 0, 0, width, height)
        if (readable !== bitmap) readable.recycle()
        val rgba = ByteArray(argb.size * 4)
        for ((i, color) in argb.withIndex()) {
            rgba[4 * i] = (color shr 16).toByte()
            rgba[4 * i + 1] = (color shr 8).toByte()
            rgba[4 * i + 2] = color.toByte()
            rgba[4 * i + 3] = (color ushr 24).toByte()
        }
        val error = Native.engineAddIcon(handle, name, width, height, rgba, false, pixelRatio, sdf)
        require(error == null) { error.orEmpty() }
    }

    /**
     * Registers SVG path data as the icon [name], replacing any icon of that name, for every map. It's drawn at the
     * screen's exact density. An [sdf] icon keeps only the shape, which the style tints with `icon_color`.
     *
     * @throws IllegalArgumentException when a size isn't positive, path data doesn't parse, or the icon is too large.
     */
    @JvmOverloads
    fun addIcon(name: String, icon: VectorIcon, sdf: Boolean = false) {
        val paths = icon.paths
        val flags = IntArray(paths.size) { i ->
            val path = paths[i]
            (if (path.fill != null) 1 else 0) or (if (path.evenOdd) 2 else 0) or (if (path.roundStroke) 4 else 0)
        }
        val error = Native.engineAddVectorIcon(
            handle,
            name,
            icon.widthDp,
            icon.heightDp,
            icon.viewBox,
            Array(paths.size) { paths[it].data },
            IntArray(paths.size) { paths[it].fill ?: 0 },
            IntArray(paths.size) { paths[it].stroke ?: 0 },
            FloatArray(paths.size) { if (paths[it].stroke != null) paths[it].strokeWidth else 0f },
            flags,
            sdf,
        )
        require(error == null) { error.orEmpty() }
    }

    /**
     * Registers an SVG document as the icon [name], replacing any icon of that name, for every map: gradients, groups,
     * opacity, clipping, masks and filters, but not text (convert it to paths). Its size is [widthDp] × [heightDp], or
     * the document's own size when both are 0. Needs a Level built with SVG support (the `svg` feature).
     *
     * @throws IllegalArgumentException when the document can't be read, or this build has no SVG support.
     */
    @JvmOverloads
    fun addSvgIcon(name: String, svg: ByteArray, widthDp: Float = 0f, heightDp: Float = 0f, sdf: Boolean = false) {
        val error = Native.engineAddSvgIcon(handle, name, svg, widthDp, heightDp, sdf)
        require(error == null) { error.orEmpty() }
    }

    /** Removes the icon [name]. Returns whether there was one. */
    fun removeIcon(name: String): Boolean = Native.engineRemoveIcon(handle, name)

    /**
     * Registers [bitmap] (ARGB_8888, not hardware) as the icon [name] at [pixelRatio], reading its premultiplied pixels
     * as they are. Returns null, or why they were refused.
     */
    internal fun addIconPixels(name: String, bitmap: Bitmap, pixelRatio: Float, pixels: ByteBuffer): String? {
        pixels.clear()
        // ARGB_8888 is R, G, B, A bytes in memory, premultiplied.
        bitmap.copyPixelsToBuffer(pixels)
        return Native.engineAddIcon(
            handle, name, bitmap.width, bitmap.height, pixels.array(), true, pixelRatio, false,
        )
    }

    /** An icon registered for markers from a bitmap or vector icon, and how many markers use it. */
    private class SharedIcon(val name: String) {
        var users = 0
    }

    /** Marker icons, by the [MarkerIcon] they were made from. Main thread only. */
    private val sharedIcons = IdentityHashMap<Any, SharedIcon>()
    private var nextIcon = 0L

    /** A fresh name for an icon the SDK registers. */
    internal fun newIconName(): String = "level.marker.${nextIcon++}"

    /** The icon for [source], [register]ing it under a fresh name if no marker uses it yet. */
    internal fun acquireIcon(source: Any, register: (String) -> Unit): String {
        val icon = sharedIcons.getOrPut(source) { SharedIcon(newIconName()).also { register(it.name) } }
        icon.users++
        return icon.name
    }

    /** One marker fewer uses [source]'s icon: the last one removes it. */
    internal fun releaseIcon(source: Any) {
        val icon = sharedIcons[source] ?: return
        if (--icon.users == 0) {
            sharedIcons.remove(source)
            removeIcon(icon.name)
        }
    }

    /** Each live map's event listener, by map id. Main thread only. */
    private val mapListeners = HashMap<Long, (JSONObject) -> Unit>()

    /** Sends the events of map [mapId] to [listener] (on the main thread) until [unlisten]. */
    internal fun listen(mapId: Long, listener: (JSONObject) -> Unit) {
        mapListeners[mapId] = listener
    }

    internal fun unlisten(mapId: Long) {
        mapListeners.remove(mapId)
    }

    private fun dispatchEvents() {
        for (text in Native.pollEvents(handle)) {
            val event = JSONObject(text)
            if (event.has("map")) {
                mapListeners[event.getLong("map")]?.invoke(event)
                continue
            }
            when (event.getString("type")) {
                "gpu_ready" -> {
                    val name = event.getString("backend")
                    backend = name
                    Log.i(TAG, "GPU ready: $name on ${event.getString("adapter")}")
                    val fallback = if (event.isNull("fallback")) null else event.getString("fallback")
                    BackendPolicy.gpuReady(context, fallback)
                    gpuMarkerViews = Build.VERSION.SDK_INT >= 29 && Native.engineIconSurfaces(handle) == 1
                }
                "failed" -> {
                    Log.e(TAG, "Level failed: ${event.getString("message")}")
                    gpuMarkerViews = false
                }
                else -> Log.d(TAG, text)
            }
        }
    }

    companion object {
        private const val TAG = "Level"
        private const val CACHE_BYTES = 250L * 1024 * 1024
        private const val DEFAULT_TILE_CACHE_BYTES = 64L * 1024 * 1024
        private const val LOW_RAM_TILE_CACHE_BYTES = 24L * 1024 * 1024

        /** `ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW`, by value: the constant is deprecated, the level still sent. */
        private const val TRIM_RUNNING_LOW = 10

        /** A bitmap's pixels per dp: its density over the baseline 160 dpi (1 when it has none). */
        private fun defaultRatio(bitmap: Bitmap): Float =
            if (bitmap.density == Bitmap.DENSITY_NONE) 1f else bitmap.density / DisplayMetrics.DENSITY_DEFAULT.toFloat()

        // Holds only the application context (see the constructor).
        @SuppressLint("StaticFieldLeak")
        @Volatile
        private var instance: LevelEngine? = null

        /** The engine, starting it if needed. */
        @JvmStatic
        fun get(context: Context): LevelEngine = instance ?: synchronized(this) {
            instance ?: LevelEngine(context.applicationContext).also { instance = it }
        }
    }
}
