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
    @JvmStatic external fun engineTrim(engine: Long)
    @JvmStatic external fun engineSetOnline(engine: Long, online: Boolean)
    @JvmStatic external fun engineSetTileCacheBytes(engine: Long, bytes: Long)

    /** Writes the built tiles' bytes and the geometry buffers' bytes to [out] (2 longs). */
    @JvmStatic external fun engineMemory(engine: Long, out: LongArray)

    /** [status]: the HTTP status, -1 for a network failure ([body] = message), -2 when cancelled. */
    @JvmStatic external fun fetchComplete(engine: Long, id: Long, status: Int, body: ByteArray?)

    /** Pending events as `kind\tdetail…` strings. */
    @JvmStatic external fun pollEvents(engine: Long): Array<String>

    /** Adds a font file: `[name, null]`, or `[null, error]`. */
    @JvmStatic external fun engineAddFont(engine: Long, data: ByteArray): Array<String?>

    /** The full names of the fonts styles can use. */
    @JvmStatic external fun engineFonts(engine: Long): Array<String>

    /** Registers RGBA pixels as an icon. Returns null, or why they were refused. */
    @JvmStatic external fun engineAddIcon(
        engine: Long,
        name: String,
        width: Int,
        height: Int,
        rgba: ByteArray,
        premultiplied: Boolean,
        pixelRatio: Float,
        sdf: Boolean,
    ): String?

    /**
     * Registers SVG path data as an icon, one array entry per path. Colours are colour ints; [flags] bits: 1 filled,
     * 2 even-odd fill, 4 round stroke. Returns null, or why it was refused.
     */
    @JvmStatic external fun engineAddVectorIcon(
        engine: Long,
        name: String,
        widthDp: Float,
        heightDp: Float,
        viewBox: FloatArray,
        paths: Array<String>,
        fills: IntArray,
        strokes: IntArray,
        strokeWidths: FloatArray,
        flags: IntArray,
        sdf: Boolean,
    ): String?

    /** Registers an SVG document as an icon (0 × 0: its own size). Returns null, or why it was refused. */
    @JvmStatic external fun engineAddSvgIcon(
        engine: Long,
        name: String,
        svg: ByteArray,
        widthDp: Float,
        heightDp: Float,
        sdf: Boolean,
    ): String?

    @JvmStatic external fun engineRemoveIcon(engine: Long, name: String): Boolean

    /** The largest side an icon can have, in px. */
    @JvmStatic external fun engineMaxIconSide(engine: Long): Int

    /** Whether icon surfaces work: 0 while the GPU isn't ready, then 1 yes, 2 no (the CPU path is used). */
    @JvmStatic external fun engineIconSurfaces(engine: Long): Int

    /**
     * A surface [width] × [height] px whose every frame becomes the icon [name] at [pixelRatio] px per dp. Returns a
     * handle for [iconSurfaceWindow] and [iconSurfaceFree], or 0 if it can't be made.
     */
    @JvmStatic external fun iconSurfaceNew(engine: Long, name: String, width: Int, height: Int, pixelRatio: Float): Long

    /** The surface to draw into; null if it can't be made. */
    @JvmStatic external fun iconSurfaceWindow(surface: Long): Surface?

    /** No more frames from the surface: its icon keeps the last one. */
    @JvmStatic external fun iconSurfaceFree(surface: Long)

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

    /** Shows labels in [language] (a BCP 47 tag; null: no preference, English first). */
    @JvmStatic external fun mapSetLanguage(map: Long, language: String?)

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

    /** The id events carry for this map. */
    @JvmStatic external fun mapId(map: Long): Long

    /** Eases to the camera over [durationMs] (0: the platform's default), keeping the padding. */
    @JvmStatic external fun mapEaseTo(
        map: Long, lng: Double, lat: Double, zoom: Double, bearing: Double, pitch: Double, durationMs: Int,
    )

    /** Flies to the camera over [durationMs] (0: by the distance), keeping the padding. */
    @JvmStatic external fun mapFlyTo(
        map: Long, lng: Double, lat: Double, zoom: Double, bearing: Double, pitch: Double, durationMs: Int,
    )

    /** Fits the bounds inside the padding plus [top]…[left] dp. [transition]: 0 jump, 1 ease, 2 fly. */
    @JvmStatic external fun mapFitBounds(
        map: Long,
        west: Double,
        south: Double,
        east: Double,
        north: Double,
        top: Double,
        right: Double,
        bottom: Double,
        left: Double,
        transition: Int,
        durationMs: Int,
    )

    /** Fits the points ([lngLat]: longitude, latitude in turn); false if none is finite. See [mapFitBounds]. */
    @JvmStatic external fun mapFitPoints(
        map: Long,
        lngLat: DoubleArray,
        top: Double,
        right: Double,
        bottom: Double,
        left: Double,
        transition: Int,
        durationMs: Int,
    ): Boolean

    /** The space the app's UI covers, in dp. */
    @JvmStatic external fun mapSetPadding(map: Long, top: Double, right: Double, bottom: Double, left: Double)
    @JvmStatic external fun mapCancelTransitions(map: Long)
    @JvmStatic external fun mapSetConstraints(
        map: Long,
        minZoom: Double,
        maxZoom: Double,
        minPitch: Double,
        maxPitch: Double,
        hasBounds: Boolean,
        west: Double,
        south: Double,
        east: Double,
        north: Double,
    )

    /** [flags]: pan 1, zoom 2, rotate 4, pitch 8, double-tap zoom 16, two-finger-tap zoom 32, one-finger zoom 64. */
    @JvmStatic external fun mapSetGestures(map: Long, flags: Int)

    /** Writes the point's screen position in dp into [out] (size ≥ 2); false behind the camera. */
    @JvmStatic external fun mapProject(map: Long, lng: Double, lat: Double, out: DoubleArray): Boolean

    /** Writes the map point at ([x], [y]) dp into [out] as lng, lat; false above the horizon. */
    @JvmStatic external fun mapUnproject(map: Long, x: Double, y: Double, out: DoubleArray): Boolean

    /** Writes west, south, east, north of what's in view into [out] (size ≥ 4). */
    @JvmStatic external fun mapVisibleBounds(map: Long, out: DoubleArray)

    /**
     * Adds a marker; returns its id, or 0 for an icon marker without an icon. [kind]: 0 icon ([icon] names it), 1 view.
     * [floats]: icon scale, tint r g b a, view width and height (dp), anchor x y, offset x y (dp), rotation, opacity,
     * collision priority. [ints]: z-index, flags (1 rotate with map, 2 visible, 4 blocks labels, 8 collides,
     * 16 clickable).
     */
    @JvmStatic external fun mapAddMarker(
        map: Long, kind: Int, lng: Double, lat: Double, icon: String?, floats: FloatArray, ints: IntArray,
    ): Long

    /** Replaces marker [id] (see [mapAddMarker]); false if there's no such marker. */
    @JvmStatic external fun mapUpdateMarker(
        map: Long, id: Long, kind: Int, lng: Double, lat: Double, icon: String?, floats: FloatArray, ints: IntArray,
    ): Boolean

    @JvmStatic external fun mapRemoveMarker(map: Long, id: Long): Boolean

    /**
     * Where the view markers are in the frame at [frameTimeNanos] (Choreographer's frame time), bottom first: ids into
     * [ids], and x, y (dp), rotation (degrees), opacity into [values], as far as they have room. Returns how many
     * there are.
     */
    @JvmStatic external fun mapMarkerLayout(map: Long, frameTimeNanos: Long, ids: LongArray, values: FloatArray): Int

    /** The markers shown at ([x], [y]) dp now, topmost first, into [ids] as far as it has room. Returns how many. */
    @JvmStatic external fun mapMarkersAt(map: Long, x: Double, y: Double, ids: LongArray): Int

    /**
     * The features drawn within [radius] dp of ([x], [y]) now, as JSON (`json.rs`); [layers] null searches every
     * layer. Blocks for at most about a frame.
     */
    @JvmStatic external fun mapQueryPoint(map: Long, x: Double, y: Double, radius: Double, layers: Array<String>?): String

    /** Like [mapQueryPoint], in the box with corners ([x0], [y0]) and ([x1], [y1]) dp. */
    @JvmStatic external fun mapQueryBox(
        map: Long, x0: Double, y0: Double, x1: Double, y1: Double, layers: Array<String>?,
    ): String

    /** ([x], [y]) dp on the map in marker [id]'s content (dp from its top-left, unrotated) into [out]; false if hidden. */
    @JvmStatic external fun mapMarkerPoint(map: Long, id: Long, x: Double, y: Double, out: FloatArray): Boolean

    /** Where marker [id] is now: x, y, width, height (dp), rotation (degrees), opacity into [out]; false if hidden. */
    @JvmStatic external fun mapMarkerPlace(map: Long, id: Long, out: FloatArray): Boolean

    /**
     * Shows the location puck at [lng], [lat], gliding there when [animated]. [accuracy] (metres) NaN or not positive:
     * no accuracy circle; [heading] (degrees from north) NaN: no heading.
     */
    @JvmStatic external fun mapSetLocation(
        map: Long, lng: Double, lat: Double, accuracy: Double, heading: Double, animated: Boolean,
    )

    /** Hides the location puck. */
    @JvmStatic external fun mapClearLocation(map: Long)

    /**
     * How the puck looks. [floats]: dot r g b a, dot radius, ring r g b a, ring width, halo r g b a, halo width,
     * accuracy fill r g b a, accuracy stroke r g b a, stroke width, heading r g b a, heading length, heading spread
     * (sRGB 0–1 with straight alpha; dp; degrees). The icon names are null for Level's own dot and cone.
     */
    @JvmStatic external fun mapSetPuckStyle(map: Long, floats: FloatArray, dotIcon: String?, headingIcon: String?)

    /** The map presents through the compositor (Android 14+, Vulkan): its frames can go into the UI's. */
    @JvmStatic external fun mapCanSync(map: Long): Boolean

    /** The UI drives the map's frames ([mapBeginHostFrame]), so they reach the screen with the UI's. */
    @JvmStatic external fun mapSetHostPaced(map: Long, on: Boolean)

    /**
     * Starts drawing the map's frame for the UI frame at [frameTimeNanos] into [transaction]; [mapFinishHostFrame]
     * waits for it. False before Android 14.
     */
    @JvmStatic external fun mapBeginHostFrame(
        map: Long,
        frameTimeNanos: Long,
        transaction: android.view.SurfaceControl.Transaction,
    ): Boolean

    /** Waits for the frame [mapBeginHostFrame] started. Bits: 1 it's in the transaction, 2 the map wants more. */
    @JvmStatic external fun mapFinishHostFrame(map: Long): Int

    // Runtime style editing (`android/style.rs`). Each edit returns null, or why it was refused (the style is then
    // unchanged).

    /** Adds a layer from JSONC below the layer [before] (null: on top). */
    @JvmStatic external fun mapAddLayer(map: Long, json: String, before: String?): String?

    @JvmStatic external fun mapRemoveLayer(map: Long, id: String): String?

    /** Sets a layer property to [valueJson], the value as JSON text; `null` resets it to its default. */
    @JvmStatic external fun mapSetLayerProperty(map: Long, layer: String, name: String, valueJson: String): String?

    /** Sets a layer's filter from expression text; null or empty removes it. */
    @JvmStatic external fun mapSetFilter(map: Long, layer: String, filter: String?): String?

    /** Adds a source from JSONC. It loads nothing until a layer draws it. */
    @JvmStatic external fun mapAddSource(map: Long, id: String, json: String): String?

    /** Removes a source; layers that draw it must go first. */
    @JvmStatic external fun mapRemoveSource(map: Long, id: String): String?

    /** Replaces a GeoJSON source's data ([data]: GeoJSON text, UTF-8). Bad data comes as a `source_error` event. */
    @JvmStatic external fun mapSetGeoJson(map: Long, source: String, data: ByteArray)

    // Feature state (Level's `docs/STYLE.md` §12): features by source and id as JSON text (`42`, `"cafe"`).

    /** Merges [stateJson] (a JSON object; a `null` value removes its key) into a feature's state. Null, or the error. */
    @JvmStatic external fun mapSetFeatureState(map: Long, source: String, idJson: String, stateJson: String): String?

    /** Removes [key] from a feature's state (null: all of it). Null, or the error. */
    @JvmStatic external fun mapRemoveFeatureState(map: Long, source: String, idJson: String, key: String?): String?

    /** A feature's state as a JSON object; null for a bad id. */
    @JvmStatic external fun mapFeatureState(map: Long, source: String, idJson: String): String?

    /** The attributions of the sources the map draws, as a JSON array of strings. */
    @JvmStatic external fun mapAttributions(map: Long): String

    /**
     * Renders the map offscreen once everything in view has loaded or [timeoutMillis] pass: RGBA pixels, opaque.
     * Blocks. [info] gets width, height and whether everything had loaded (1). Null if it can't render.
     */
    @JvmStatic external fun mapSnapshot(map: Long, timeoutMillis: Long, info: IntArray): ByteArray?
}
