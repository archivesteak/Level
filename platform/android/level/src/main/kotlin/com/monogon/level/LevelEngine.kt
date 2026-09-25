package com.monogon.level

import android.annotation.SuppressLint
import android.content.Context
import android.os.Handler
import android.os.Looper
import android.util.Log
import com.monogon.level.internal.Native
import com.monogon.level.internal.TileFetcher
import java.io.File

/**
 * The process-wide map engine: the GPU, worker threads and tile cache every map shares.
 *
 * It's started automatically at app launch (see [LevelInitializer]) so the GPU is warm by the time a map appears.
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

    init {
        val fetcher = TileFetcher()
        val cacheDir = File(context.cacheDir, "level").absolutePath
        handle = Native.engineNew(cacheDir, CACHE_BYTES, BackendPolicy.choose(context), fetcher) {
            mainHandler.post(drainEvents)
        }
        fetcher.engine = handle
    }

    private fun dispatchEvents() {
        for (event in Native.pollEvents(handle)) {
            val parts = event.split('\t')
            when (parts[0]) {
                "gpu_ready" -> {
                    backend = parts.getOrNull(1)
                    Log.i(TAG, "GPU ready: ${parts.getOrNull(1)} on ${parts.getOrNull(2)}")
                    BackendPolicy.gpuReady(context, parts.getOrNull(1))
                }
                "failed" -> Log.e(TAG, "Level failed: ${parts.getOrNull(1)}")
                else -> Log.d(TAG, event)
            }
        }
    }

    companion object {
        private const val TAG = "Level"
        private const val CACHE_BYTES = 250L * 1024 * 1024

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
