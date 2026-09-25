//! JNI entry points for `com.monogon.level.internal.Native` (platform/android/level).
//!
//! Engines and maps cross into Kotlin as opaque `long` handles (boxed Rust objects). Every entry point catches panics
//! (`with_env(..).resolve::<ThrowRuntimeExAndDefault>()` turns them into a Java `RuntimeException`).

mod host;
mod vsync;

use std::sync::Arc;

use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{
    JByteArray, JClass, JDoubleArray, JFloatArray, JIntArray, JLongArray, JObject, JObjectArray, JString,
};
use jni::sys::{jboolean, jdouble, jfloat, jint, jlong};
use jni::{EnvUnowned, JavaVM};
use level::{
    BackendChoice, Camera, Engine, EngineConfig, Event, FetchResult, FrameClock, GpuOptions, LngLat, Map, MapStyle,
    Pointer, SurfaceSource, TouchEvent, TouchKind,
};
use ndk::native_window::NativeWindow;
use raw_window_handle::{AndroidDisplayHandle, AndroidNdkWindowHandle, RawDisplayHandle, RawWindowHandle};

use host::JavaFetcher;
use vsync::Choreographer;

struct EngineHandle {
    engine: Engine,
    fetcher: Arc<JavaFetcher>,
    _vsync: Arc<Choreographer>,
}

struct MapHandle {
    map: Map,
    /// The window the map draws into. Released only after the engine has dropped its surface.
    window: Option<NativeWindow>,
}

/// # Safety
/// `handle` must be a live handle returned by `engineNew`.
unsafe fn engine<'a>(handle: jlong) -> &'a EngineHandle {
    // SAFETY: guaranteed by the caller (the Kotlin SDK owns the handle and frees it once).
    unsafe { &*(handle as *const EngineHandle) }
}

/// # Safety
/// `handle` must be a live handle returned by `mapNew`, used from one thread at a time (the UI thread).
unsafe fn map<'a>(handle: jlong) -> &'a mut MapHandle {
    // SAFETY: guaranteed by the caller.
    unsafe { &mut *(handle as *mut MapHandle) }
}

/// Called by the JVM when `System.loadLibrary("level")` loads us: routes `log` output to logcat and records the VM.
#[unsafe(no_mangle)]
pub extern "system" fn JNI_OnLoad(vm: *mut jni::sys::JavaVM, _reserved: *mut std::ffi::c_void) -> jint {
    android_logger::init_once(
        android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("Level"),
    );
    // SAFETY: the JVM passes its own, valid JavaVM pointer; this initialises jni's JavaVM singleton.
    let _ = unsafe { JavaVM::from_raw(vm) };
    std::panic::set_hook(Box::new(|info| log::error!("Rust panic: {info}")));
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

/// `engineNew(cacheDir, cacheMaxBytes, backend (0 auto, 1 Vulkan, 2 GLES), fetcher: TileFetcher, waker: Runnable)`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_engineNew<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    cache_dir: JString<'caller>,
    cache_max_bytes: jlong,
    backend: jint,
    fetcher: JObject<'caller>,
    waker: JObject<'caller>,
) -> jlong {
    env.with_env(|env| -> jni::errors::Result<jlong> {
        let cache_dir = cache_dir.try_to_string(env)?;
        let fetcher = JavaFetcher::new(env.new_global_ref(&fetcher)?);
        let waker = host::waker(env.new_global_ref(&waker)?);
        let vsync = Choreographer::start();
        let mut config = EngineConfig::new(fetcher.clone());
        config.cache_dir = (!cache_dir.is_empty()).then(|| cache_dir.into());
        config.cache_max_bytes = cache_max_bytes.max(0) as u64;
        config.gpu = GpuOptions {
            backend: match backend {
                1 => BackendChoice::Vulkan,
                2 => BackendChoice::Gles,
                _ => BackendChoice::Auto,
            },
            ..GpuOptions::default()
        };
        config.frame_clock = FrameClock::External(vsync.clone());
        config.waker = Some(waker);
        let engine = Engine::new(config);
        vsync.connect(engine.vsync_sink());
        Ok(Box::into_raw(Box::new(EngineHandle { engine, fetcher, _vsync: vsync })) as jlong)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_engineFree(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
) {
    if handle != 0 {
        // SAFETY: the Kotlin SDK frees each engine handle exactly once, after freeing its maps.
        drop(unsafe { Box::from_raw(handle as *mut EngineHandle) });
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_enginePause(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
) {
    // SAFETY: live handle from engineNew.
    unsafe { engine(handle) }.engine.pause();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_engineResume(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
) {
    // SAFETY: live handle from engineNew.
    unsafe { engine(handle) }.engine.resume();
}

/// `fetchComplete(engine, id, status, body)`: `status` is the HTTP status, `-1` for a network failure (with the
/// message in `body` as UTF-8), `-2` when cancelled.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_fetchComplete<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    id: jlong,
    status: jint,
    body: JByteArray<'caller>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let bytes = if body.is_null() { Vec::new() } else { env.convert_byte_array(&body)? };
        let result = match status {
            -2 => FetchResult::Cancelled,
            -1 => FetchResult::Failed(String::from_utf8_lossy(&bytes).into_owned()),
            status => level::fetch::result_from_status(status.clamp(0, u16::MAX as i32) as u16, bytes),
        };
        // SAFETY: live handle from engineNew.
        unsafe { engine(handle) }.fetcher.complete(id as u64, result);
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// Drains engine events as display strings (`kind\tdetail…`), for the Kotlin side to dispatch.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_pollEvents<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
) -> JObjectArray<'caller, JString<'caller>> {
    env.with_env(|env| -> jni::errors::Result<_> {
        // SAFETY: live handle from engineNew.
        let events = unsafe { engine(handle) }.engine.poll_events();
        let array = JObjectArray::<JString>::new(env, events.len(), JString::null())?;
        for (i, event) in events.iter().enumerate() {
            let text = match event {
                Event::GpuReady { backend, adapter } => format!("gpu_ready\t{backend}\t{adapter}"),
                Event::Failed { message } => format!("failed\t{message}"),
                Event::FirstFrame(map) => format!("first_frame\t{}", map.0),
            };
            let text = env.new_string(text)?;
            array.set_element(env, i, &text)?;
        }
        Ok(array)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapNew(engine, lng, lat, zoom, bearing, pitch)`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapNew(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    engine_handle: jlong,
    lng: jdouble,
    lat: jdouble,
    zoom: jdouble,
    bearing: jdouble,
    pitch: jdouble,
) -> jlong {
    let camera = Camera::new(LngLat::new(lng, lat), zoom).with_bearing(bearing).with_pitch(pitch);
    // SAFETY: live handle from engineNew.
    let map = unsafe { engine(engine_handle) }.engine.create_map(camera);
    Box::into_raw(Box::new(MapHandle { map, window: None })) as jlong
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapFree(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
) {
    if handle != 0 {
        // SAFETY: the Kotlin SDK frees each map handle exactly once.
        let mut map = unsafe { Box::from_raw(handle as *mut MapHandle) };
        map.map.detach_surface();
        map.window = None;
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapAttachSurface<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    surface: JObject<'caller>,
    width: jint,
    height: jint,
    density: jfloat,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        // SAFETY: live map handle.
        let map = unsafe { map(handle) };
        // SAFETY: `env` is this thread's JNIEnv and `surface` a valid android.view.Surface local reference.
        let window = unsafe { NativeWindow::from_surface(env.get_raw().cast(), surface.as_raw().cast()) };
        let Some(window) = window else {
            log::error!("ANativeWindow_fromSurface failed");
            return Ok(());
        };
        let raw_window = RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(window.ptr().cast()));
        let raw_display = RawDisplayHandle::Android(AndroidDisplayHandle::new());
        vsync::set_frame_rate(&window, 120.0);
        // SAFETY: `window` is kept in the map handle until `detach_surface` has returned (see mapDetachSurface).
        let source = unsafe { SurfaceSource::raw(raw_display, raw_window) };
        // Replacing a window: make sure the engine has let go of the old one before releasing it.
        if map.window.is_some() {
            map.map.detach_surface();
        }
        map.map.attach_surface(source, width.max(1) as u32, height.max(1) as u32, density);
        map.window = Some(window);
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapResize(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
    width: jint,
    height: jint,
    density: jfloat,
) {
    // SAFETY: live map handle.
    unsafe { map(handle) }.map.resize(width.max(1) as u32, height.max(1) as u32, density);
}

/// Blocks until the engine has released the surface, then releases the window: exactly what
/// `SurfaceHolder.Callback.surfaceDestroyed` requires.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapDetachSurface(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
) {
    // SAFETY: live map handle.
    let map = unsafe { map(handle) };
    map.map.detach_surface();
    map.window = None;
}

/// `mapSetBackground(map, argb)`: an Android colour int.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapSetBackground(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
    argb: jint,
) {
    let [a, r, g, b] = (argb as u32).to_be_bytes().map(|c| f32::from(c) / 255.0);
    // SAFETY: live map handle.
    unsafe { map(handle) }.map.set_background([r, g, b, a]);
}

/// `mapSetStyleBuiltin(map, style)`: 0 is Level Light.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapSetStyleBuiltin(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
    style: jint,
) {
    let style = match style {
        0 => MapStyle::light(),
        other => {
            log::error!("unknown built-in style {other}");
            return;
        }
    };
    // SAFETY: live map handle.
    unsafe { map(handle) }.map.set_style(style);
}

/// `mapSetStyleJson(map, jsonc)`: shows a Level Style document; returns null, or every problem found (the map then
/// keeps its style).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapSetStyleJson<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    jsonc: JString<'caller>,
) -> JString<'caller> {
    env.with_env(|env| -> jni::errors::Result<JString<'caller>> {
        match MapStyle::from_jsonc(&jsonc.try_to_string(env)?) {
            Ok(style) => {
                // SAFETY: live map handle.
                unsafe { map(handle) }.map.set_style(style);
                Ok(JString::null())
            }
            Err(error) => env.new_string(error.to_string()),
        }
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapSetTheme(map, theme, animated)`: a null theme is the style's base palette.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapSetTheme<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    theme: JString<'caller>,
    animated: jboolean,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let theme = if theme.is_null() { None } else { Some(theme.try_to_string(env)?) };
        // SAFETY: live map handle.
        unsafe { map(handle) }.map.set_theme(theme.as_deref(), animated);
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>();
}

/// `mapCamera(map, out)`: writes `[lng, lat, zoom, bearing, pitch]` into `out` (at least 5 long).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapCamera<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    out: JDoubleArray<'caller>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        // SAFETY: live map handle.
        let c = unsafe { map(handle) }.map.camera();
        out.set_region(env, 0, &[c.center.lng, c.center.lat, c.zoom, c.bearing, c.pitch])
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapJumpTo(map, lng, lat, zoom, bearing, pitch)`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapJumpTo(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
    lng: jdouble,
    lat: jdouble,
    zoom: jdouble,
    bearing: jdouble,
    pitch: jdouble,
) {
    // SAFETY: live map handle.
    let map = &unsafe { map(handle) }.map;
    // Keep the content padding the app set.
    let padding = map.camera().padding;
    map.jump_to(Camera::new(LngLat::new(lng, lat), zoom).with_bearing(bearing).with_pitch(pitch).with_padding(padding));
}

/// `mapTouch(map, kind, timeNs, actionPointerId, ids, xy, historyTimesNs, historyXy)`: a `MotionEvent`. `kind` is
/// `TouchKind` in order (0 down, 1 pointer down, 2 move, 3 pointer up, 4 up, 5 cancel); `ids` has every pointer's id and
/// `xy` their positions in dp (x0, y0, x1, y1…); the history arrays hold `n` older samples (oldest first), each with
/// every pointer's position, or are null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapTouch<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    kind: jint,
    time_ns: jlong,
    action_pointer_id: jint,
    ids: JIntArray<'caller>,
    xy: JFloatArray<'caller>,
    history_times_ns: JLongArray<'caller>,
    history_xy: JFloatArray<'caller>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let kind = match kind {
            0 => TouchKind::Down,
            1 => TouchKind::PointerDown,
            2 => TouchKind::Move,
            3 => TouchKind::PointerUp,
            4 => TouchKind::Up,
            _ => TouchKind::Cancel,
        };
        let mut id_buf = vec![0; ids.len(env)?];
        ids.get_region(env, 0, &mut id_buf)?;
        let n = id_buf.len();
        let mut xy_buf = vec![0.0; xy.len(env)?.min(2 * n)];
        xy.get_region(env, 0, &mut xy_buf)?;
        let pointers: Vec<Pointer> = id_buf
            .iter()
            .zip(xy_buf.chunks_exact(2))
            .map(|(&id, p)| Pointer::new(id as u32, f64::from(p[0]), f64::from(p[1])))
            .collect();

        let (mut times, mut history) = (Vec::new(), Vec::new());
        if !history_times_ns.is_null() && !history_xy.is_null() && n > 0 {
            let mut time_buf = vec![0; history_times_ns.len(env)?];
            history_times_ns.get_region(env, 0, &mut time_buf)?;
            let mut hxy = vec![0.0; history_xy.len(env)?.min(time_buf.len() * 2 * n)];
            history_xy.get_region(env, 0, &mut hxy)?;
            // Whole samples only.
            let samples = hxy.len() / (2 * n);
            times = time_buf[..samples].iter().map(|&t| t.max(0) as u64).collect();
            history = hxy
                .chunks_exact(2)
                .enumerate()
                .map(|(i, p)| Pointer::new(id_buf[i % n] as u32, f64::from(p[0]), f64::from(p[1])))
                .collect();
        }
        let event = TouchEvent::new(kind, time_ns.max(0) as u64, action_pointer_id as u32, &pointers)
            .with_history(&times, &history);
        // SAFETY: live map handle.
        unsafe { map(handle) }.map.touch(&event);
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `mapScrollZoom(map, delta, x, y, animated)`: a mouse wheel (`animated`) or trackpad scroll, in levels, around a
/// point in dp.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapScrollZoom(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
    delta: jdouble,
    x: jdouble,
    y: jdouble,
    animated: jboolean,
) {
    // SAFETY: live map handle.
    unsafe { map(handle) }.map.scroll_zoom(delta, x, y, animated);
}
