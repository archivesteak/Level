package com.monogon.level.internal

/** The JNI surface of `liblevel.so` (crates/level-ffi). Everything else in the SDK goes through here. */
internal object Native {
    init {
        System.loadLibrary("level")
    }

    @JvmStatic
    external fun version(): String
}
