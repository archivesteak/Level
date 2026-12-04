package com.monogon.level

import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log
import androidx.core.content.edit
import java.io.File

/**
 * Chooses Vulkan or OpenGL ES (docs/PLAN.md §4.9): Vulkan on Android 10+ with Vulkan 1.1 hardware, unless it failed on
 * this system before. It failed when:
 * - the engine fell back to OpenGL ES at start-up (the driver is on Level's denylist, or failed or panicked starting
 *   or compiling the map's shaders), or
 * - a launch died while Vulkan started or presented its first frame: the engine keeps a canary file in the cache
 *   folder meanwhile, which then outlives the process.
 *
 * A failure is remembered for the system version it happened on ([Build.FINGERPRINT]): an OS update, which brings
 * new GPU drivers, gets Vulkan another try.
 */
internal object BackendPolicy {
    private const val TAG = "Level"
    private const val PREFS = "level.backend"
    private const val KEY_FAILED_ON = "vulkan_failed_on"
    private const val KEY_REASON = "vulkan_failed_because"
    /** The engine's canary, in its cache folder (`gpu_thread::Canary`). */
    private const val CANARY = "vulkan.canary"
    private const val VULKAN_1_1 = 0x401000

    const val VULKAN = 1
    const val GLES = 2

    /** Picks the backend for an engine caching in [cacheDir]. */
    fun choose(context: Context, cacheDir: File): Int {
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        val canary = File(cacheDir, CANARY)
        if (canary.exists()) {
            remember(context, "the last launch died starting Vulkan or presenting its first frame")
            canary.delete()
        }
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return GLES
        if (!context.packageManager.hasSystemFeature(PackageManager.FEATURE_VULKAN_HARDWARE_VERSION, VULKAN_1_1)) {
            return GLES
        }
        if (prefs.getString(KEY_FAILED_ON, null) == Build.FINGERPRINT) {
            Log.i(TAG, "OpenGL ES: Vulkan failed on this system (${prefs.getString(KEY_REASON, null)})")
            return GLES
        }
        return VULKAN
    }

    /** The GPU came up; [fallback] is why Vulkan didn't, when it was asked for and OpenGL ES came up instead. */
    fun gpuReady(context: Context, fallback: String?) {
        if (fallback != null) remember(context, fallback)
    }

    private fun remember(context: Context, reason: String) {
        Log.w(TAG, "Vulkan failed: $reason. Using OpenGL ES on this system from now on.")
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit(commit = true) {
            putString(KEY_FAILED_ON, Build.FINGERPRINT)
            putString(KEY_REASON, reason)
        }
    }
}
