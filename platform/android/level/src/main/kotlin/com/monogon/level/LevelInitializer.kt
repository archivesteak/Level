package com.monogon.level

import android.content.Context
import androidx.startup.Initializer

/** Starts the [LevelEngine] at app launch (androidx.startup), so the GPU is ready by the time a map is shown. */
class LevelInitializer : Initializer<LevelEngine> {
    override fun create(context: Context): LevelEngine = LevelEngine.get(context)

    override fun dependencies(): List<Class<out Initializer<*>>> = emptyList()
}
