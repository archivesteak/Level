package com.monogon.level

import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.content.edit

/**
 * Chooses Vulkan or OpenGL ES (docs/PLAN.md §4.9): Vulkan on Android 10+ with Vulkan 1.1 hardware, unless a previous
 * launch never finished starting Vulkan (the "canary"), in which case this device uses OpenGL ES from then on.
 */
internal object BackendPolicy {
    private const val PREFS = "level.backend"
    private const val KEY_CANARY = "vulkan_starting"
    private const val KEY_VULKAN_BROKEN = "vulkan_broken"
    private const val VULKAN_1_1 = 0x401000

    const val VULKAN = 1
    const val GLES = 2

    fun choose(context: Context): Int {
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        if (prefs.getBoolean(KEY_CANARY, false)) {
            // The last Vulkan start never reached "GPU ready": treat Vulkan as broken on this device.
            prefs.edit(commit = true) {
                putBoolean(KEY_VULKAN_BROKEN, true)
                putBoolean(KEY_CANARY, false)
            }
        }
        val vulkanOk = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q &&
            context.packageManager.hasSystemFeature(PackageManager.FEATURE_VULKAN_HARDWARE_VERSION, VULKAN_1_1) &&
            !prefs.getBoolean(KEY_VULKAN_BROKEN, false)
        if (!vulkanOk) return GLES
        prefs.edit(commit = true) { putBoolean(KEY_CANARY, true) }
        return VULKAN
    }

    /** The GPU came up: clear the canary. */
    fun gpuReady(context: Context, backend: String?) {
        if (backend == "Vulkan") {
            context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit { putBoolean(KEY_CANARY, false) }
        }
    }
}
