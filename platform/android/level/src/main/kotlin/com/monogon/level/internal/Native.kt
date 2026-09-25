package com.monogon.level.internal

import android.view.Surface

/** The JNI surface of `liblevel.so` (crates/level-ffi/src/android). Everything else in the SDK goes through here. */
internal object Native {
    init {
        System.loadLibrary("level")
    }

    @JvmStatic external fun version(): String

    /** Starts an engine. [backend]: 0 automatic, 1 Vulkan, 2 OpenGL ES. Returns a handle for the other calls. */
    @JvmStatic external fun engineNew(
        cacheDir: String,
        cacheMaxBytes: Long,
        backend: Int,
        fetcher: TileFetcher,
        waker: Runnable,
    ): Long

    @JvmStatic external fun engineFree(engine: Long)
    @JvmStatic external fun enginePause(engine: Long)
    @JvmStatic external fun engineResume(engine: Long)

    /** [status]: the HTTP status, -1 for a network failure ([body] = message), -2 when cancelled. */
    @JvmStatic external fun fetchComplete(engine: Long, id: Long, status: Int, body: ByteArray?)

    /** Pending events as `kind\tdetail…` strings. */
    @JvmStatic external fun pollEvents(engine: Long): Array<String>

    @JvmStatic external fun mapNew(engine: Long, lng: Double, lat: Double, zoom: Double, bearing: Double, pitch: Double): Long
    @JvmStatic external fun mapFree(map: Long)
    @JvmStatic external fun mapAttachSurface(map: Long, surface: Surface, width: Int, height: Int, density: Float)
    @JvmStatic external fun mapResize(map: Long, width: Int, height: Int, density: Float)

    /** Returns only once the engine has let go of the surface. */
    @JvmStatic external fun mapDetachSurface(map: Long)
    @JvmStatic external fun mapSetBackground(map: Long, argb: Int)

    /** [style]: 0 is Level Light. */
    @JvmStatic external fun mapSetStyleBuiltin(map: Long, style: Int)

    /** Shows a Level Style document. Returns null, or every problem found (the map then keeps its style). */
    @JvmStatic external fun mapSetStyleJson(map: Long, jsonc: String): String?

    /** Shows the style in [theme] (null: its base palette), cross-fading when [animated]. */
    @JvmStatic external fun mapSetTheme(map: Long, theme: String?, animated: Boolean)

    /** Writes `[lng, lat, zoom, bearing, pitch]` into [out] (size ≥ 5). */
    @JvmStatic external fun mapCamera(map: Long, out: DoubleArray)
    @JvmStatic external fun mapJumpTo(map: Long, lng: Double, lat: Double, zoom: Double, bearing: Double, pitch: Double)

    /**
     * A touch event. [kind]: 0 down, 1 pointer down, 2 move, 3 pointer up, 4 up, 5 cancel. [ids] lists every pointer
     * that's down (including one going up) and [xy] their positions in dp. The history arrays hold older samples of a
     * move, oldest first, each with every pointer's position; null when there are none. Times are uptime nanoseconds.
     */
    @JvmStatic external fun mapTouch(
        map: Long,
        kind: Int,
        timeNs: Long,
        actionPointerId: Int,
        ids: IntArray,
        xy: FloatArray,
        historyTimesNs: LongArray?,
        historyXy: FloatArray?,
    )

    /** Zooms by [delta] levels around ([x], [y]) in dp: a mouse wheel ([animated]) or a trackpad. */
    @JvmStatic external fun mapScrollZoom(map: Long, delta: Double, x: Double, y: Double, animated: Boolean)
}
