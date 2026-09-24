//! JNI entry points for `com.monogon.level.internal.Native` (platform/android/level).

use jni::EnvUnowned;
use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{JClass, JString};

/// Called by the JVM when `System.loadLibrary("level")` loads us: routes `log` output to logcat.
#[unsafe(no_mangle)]
pub extern "system" fn JNI_OnLoad(_vm: *mut jni::sys::JavaVM, _reserved: *mut std::ffi::c_void) -> jni::sys::jint {
    android_logger::init_once(
        android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("Level"),
    );
    log::info!("Level {} loaded", level::VERSION);
    jni::sys::JNI_VERSION_1_6
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_version<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
) -> JString<'caller> {
    env.with_env(|env| env.new_string(level::VERSION)).resolve::<ThrowRuntimeExAndDefault>()
}
