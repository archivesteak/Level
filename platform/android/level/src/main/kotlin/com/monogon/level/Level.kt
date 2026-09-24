package com.monogon.level

import com.monogon.level.internal.Native

/** Level, a map engine for apps. */
object Level {
    /** The version of the native engine that's loaded. */
    val version: String
        get() = Native.version()
}
