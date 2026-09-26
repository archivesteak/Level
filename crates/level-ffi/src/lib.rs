//! Level's C ABI and JNI bindings. This crate builds the native library that the Android and iOS SDKs load
//! (`liblevel.so` on Android, `liblevel.a` inside `Level.xcframework` on iOS).

use std::ffi::c_char;

#[cfg(target_os = "android")]
mod android;
pub mod capi;
mod json;

/// Returns the Level version as a static, NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub extern "C" fn lvl_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast()
}
