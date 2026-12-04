//! JNI entry points for `com.monogon.level.internal.Native` (platform/android/level).
//!
//! Engines and maps cross into Kotlin as opaque `long` handles (boxed Rust objects). Every entry point catches panics
//! (`with_env(..).resolve::<ThrowRuntimeExAndDefault>()` turns them into a Java `RuntimeException`).

mod control;
mod feature_state;
mod host;
mod location;
mod query;
mod vsync;

mod style;

use std::sync::Arc;

use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{
    JByteArray, JClass, JDoubleArray, JFloatArray, JIntArray, JLongArray, JObject, JObjectArray, JString,
};
use jni::sys::{jboolean, jdouble, jfloat, jint, jlong};
use jni::{EnvUnowned, JavaVM};
use level::{
    BackendChoice, Camera, Engine, EngineConfig, FetchResult, FrameClock, GpuOptions, IconImage, LngLat, Map, MapStyle,
    Pointer, SurfaceSource, TouchEvent, TouchKind, VectorIcon, VectorPath, VectorStroke,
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
    /// A host frame being drawn (`mapBeginHostFrame`), and the transaction it goes into, kept alive until then.
    host_frame: Option<(level::HostFrame, jni::refs::Global<JObject<'static>>)>,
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

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_engineTrim(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
) {
    // SAFETY: live handle from engineNew.
    unsafe { engine(handle) }.engine.trim();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_engineSetOnline(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
    online: jboolean,
) {
    // SAFETY: live handle from engineNew.
    unsafe { engine(handle) }.engine.set_online(online);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_engineSetTileCacheBytes(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
    bytes: jlong,
) {
    // SAFETY: live handle from engineNew.
    unsafe { engine(handle) }.engine.set_tile_cache_bytes(u64::try_from(bytes).unwrap_or(0));
}

/// `engineMemory(engine, out)`: writes the built tiles' bytes and the geometry buffers' bytes to `out`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_engineMemory<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    out: JLongArray<'caller>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        // SAFETY: live handle from engineNew.
        let memory = unsafe { engine(handle) }.engine.memory();
        let long = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        out.set_region(env, 0, &[long(memory.tiles), long(memory.geometry_buffers), long(memory.geometry)])
    })
    .resolve::<ThrowRuntimeExAndDefault>()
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

/// Drains engine events as JSON objects (see `json.rs`), for the Kotlin side to dispatch.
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
            let text = env.new_string(crate::json::event(event))?;
            array.set_element(env, i, &text)?;
        }
        Ok(array)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// A Java string for an error message, or null.
fn error_string<'caller, E: std::fmt::Display>(
    env: &mut jni::Env<'caller>,
    result: Result<(), E>,
) -> jni::errors::Result<JString<'caller>> {
    match result {
        Ok(()) => Ok(JString::null()),
        Err(e) => env.new_string(e.to_string()),
    }
}

/// An Android colour int (`0xAARRGGBB`) as RGBA bytes.
fn argb(color: jint) -> [u8; 4] {
    let [a, r, g, b] = color.to_be_bytes();
    [r, g, b, a]
}

/// `engineAddFont(engine, data)`: `[name, null]`, or `[null, error]` when the data isn't a usable font.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_engineAddFont<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    data: JByteArray<'caller>,
) -> JObjectArray<'caller, JString<'caller>> {
    env.with_env(|env| -> jni::errors::Result<_> {
        let data = env.convert_byte_array(&data)?;
        // SAFETY: live handle from engineNew.
        let added = unsafe { engine(handle) }.engine.add_font(data);
        let out = JObjectArray::<JString>::new(env, 2, JString::null())?;
        let (index, text) = match added {
            Ok(name) => (0, name),
            Err(error) => (1, error.to_string()),
        };
        let text = env.new_string(text)?;
        out.set_element(env, index, &text)?;
        Ok(out)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `engineFonts(engine)`: the full names of the fonts styles can use.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_engineFonts<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
) -> JObjectArray<'caller, JString<'caller>> {
    env.with_env(|env| -> jni::errors::Result<_> {
        // SAFETY: live handle from engineNew.
        let fonts = unsafe { engine(handle) }.engine.fonts();
        let out = JObjectArray::<JString>::new(env, fonts.len(), JString::null())?;
        for (i, name) in fonts.iter().enumerate() {
            let name = env.new_string(name)?;
            out.set_element(env, i, &name)?;
        }
        Ok(out)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `engineAddIcon(engine, name, width, height, rgba, premultiplied, pixelRatio, sdf)`: null, or why the image was
/// refused.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_monogon_level_internal_Native_engineAddIcon<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    name: JString<'caller>,
    width: jint,
    height: jint,
    rgba: JByteArray<'caller>,
    premultiplied: jboolean,
    pixel_ratio: jfloat,
    sdf: jboolean,
) -> JString<'caller> {
    env.with_env(|env| -> jni::errors::Result<JString<'caller>> {
        let name = name.try_to_string(env)?;
        let pixels = env.convert_byte_array(&rgba)?;
        let image = IconImage {
            width: width.max(0) as u32,
            height: height.max(0) as u32,
            pixels: &pixels,
            premultiplied,
            pixel_ratio,
        };
        // SAFETY: live handle from engineNew.
        let result = unsafe { engine(handle) }.engine.add_icon(&name, &image, sdf);
        error_string(env, result)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `engineAddVectorIcon(engine, name, widthDp, heightDp, viewBox, paths, fills, strokes, strokeWidths, flags, sdf)`:
/// one entry per path in each array. Colours are Android colour ints; `flags` bits: 1 filled, 2 even-odd fill, 4 round
/// stroke. Returns null, or why the icon was refused.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_monogon_level_internal_Native_engineAddVectorIcon<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    name: JString<'caller>,
    width_dp: jfloat,
    height_dp: jfloat,
    view_box: JFloatArray<'caller>,
    paths: JObjectArray<'caller, JString<'caller>>,
    fills: JIntArray<'caller>,
    strokes: JIntArray<'caller>,
    stroke_widths: JFloatArray<'caller>,
    flags: JIntArray<'caller>,
    sdf: jboolean,
) -> JString<'caller> {
    env.with_env(|env| -> jni::errors::Result<JString<'caller>> {
        let name = name.try_to_string(env)?;
        let mut rect = [0.0f32; 4];
        view_box.get_region(env, 0, &mut rect)?;
        let count = paths.len(env)?;
        let (mut fill, mut stroke, mut width, mut flag) =
            (vec![0; count], vec![0; count], vec![0.0f32; count], vec![0; count]);
        fills.get_region(env, 0, &mut fill)?;
        strokes.get_region(env, 0, &mut stroke)?;
        stroke_widths.get_region(env, 0, &mut width)?;
        flags.get_region(env, 0, &mut flag)?;
        let mut vector_paths = Vec::with_capacity(count);
        for i in 0..count {
            let data = paths.get_element(env, i)?.try_to_string(env)?;
            vector_paths.push(VectorPath {
                data,
                fill: (flag[i] & 1 != 0).then(|| argb(fill[i])),
                even_odd: flag[i] & 2 != 0,
                stroke: (width[i] > 0.0).then(|| VectorStroke {
                    color: argb(stroke[i]),
                    width: width[i],
                    round: flag[i] & 4 != 0,
                }),
            });
        }
        let icon = VectorIcon { size_dp: [width_dp, height_dp], view_box: rect, paths: vector_paths };
        // SAFETY: live handle from engineNew.
        let result = unsafe { engine(handle) }.engine.add_vector_icon(&name, icon, sdf);
        error_string(env, result)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `engineAddSvgIcon(engine, name, svg, widthDp, heightDp, sdf)`: a size of 0 × 0 uses the document's. Returns null, or
/// why the document was refused (also when Level was built without SVG support).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_monogon_level_internal_Native_engineAddSvgIcon<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    name: JString<'caller>,
    svg: JByteArray<'caller>,
    width_dp: jfloat,
    height_dp: jfloat,
    sdf: jboolean,
) -> JString<'caller> {
    env.with_env(|env| -> jni::errors::Result<JString<'caller>> {
        let name = name.try_to_string(env)?;
        let svg = env.convert_byte_array(&svg)?;
        let size = (width_dp != 0.0 || height_dp != 0.0).then_some([width_dp, height_dp]);
        // SAFETY: live handle from engineNew.
        let engine = &unsafe { engine(handle) }.engine;
        #[cfg(feature = "svg")]
        let result = engine.add_svg_icon(&name, &svg, size, sdf).map_err(|e| e.to_string());
        #[cfg(not(feature = "svg"))]
        let result: Result<(), String> = {
            let _ = (engine, name, svg, size, sdf);
            Err("this build of Level has no SVG support (the `svg` feature)".into())
        };
        error_string(env, result)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `engineRemoveIcon(engine, name)`: whether there was one.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_engineRemoveIcon<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    name: JString<'caller>,
) -> jboolean {
    env.with_env(|env| -> jni::errors::Result<jboolean> {
        let name = name.try_to_string(env)?;
        // SAFETY: live handle from engineNew.
        Ok(unsafe { engine(handle) }.engine.remove_icon(&name))
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `engineMaxIconSide(engine)`: the largest side an icon can have, in px.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_engineMaxIconSide(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
) -> jint {
    // SAFETY: live handle from engineNew.
    unsafe { engine(handle) }.engine.max_icon_side() as jint
}

/// `engineIconSurfaces(engine)`: 0 while the GPU isn't ready, then 1 if icon surfaces work here, 2 if not.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_engineIconSurfaces(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    handle: jlong,
) -> jint {
    // SAFETY: live handle from engineNew.
    match unsafe { engine(handle) }.engine.icon_surfaces_supported() {
        None => 0,
        Some(true) => 1,
        Some(false) => 2,
    }
}

/// `iconSurfaceNew(engine, name, width, height, pixelRatio)`: a surface whose frames become the icon `name` (see
/// `Engine::create_icon_surface`), as a handle for `iconSurfaceWindow` and `iconSurfaceFree`; 0 if it can't be made
/// (logged).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_iconSurfaceNew<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    name: JString<'caller>,
    width: jint,
    height: jint,
    pixel_ratio: jfloat,
) -> jlong {
    env.with_env(|env| -> jni::errors::Result<jlong> {
        let name = name.try_to_string(env)?;
        // SAFETY: live handle from engineNew.
        let engine = &unsafe { engine(handle) }.engine;
        match engine.create_icon_surface(&name, width.max(0) as u32, height.max(0) as u32, pixel_ratio) {
            Ok(surface) => Ok(Box::into_raw(Box::new(surface)) as jlong),
            Err(e) => {
                log::warn!("icon surface for {name:?}: {e}");
                Ok(0)
            }
        }
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `iconSurfaceWindow(surface)`: a Java `Surface` to draw into (null if it can't be made).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_iconSurfaceWindow<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    surface: jlong,
) -> JObject<'caller> {
    env.with_env(|env| -> jni::errors::Result<JObject<'caller>> {
        // SAFETY: a live handle from iconSurfaceNew.
        let surface = unsafe { &*(surface as *const level::IconSurface) };
        // SAFETY: `env` is this thread's JNIEnv; the result is a new local reference in its frame.
        Ok(unsafe { JObject::from_raw(env, surface.java_surface(env.get_raw().cast()).cast()) })
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}

/// `iconSurfaceFree(surface)`: no more frames from it; its icon keeps the last one.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_iconSurfaceFree(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    surface: jlong,
) {
    if surface != 0 {
        // SAFETY: a handle from iconSurfaceNew, freed once (the Kotlin SDK owns it).
        drop(unsafe { Box::from_raw(surface as *mut level::IconSurface) });
    }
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
    Box::into_raw(Box::new(MapHandle { map, window: None, host_frame: None })) as jlong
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
        // A frame still going into a transaction finishes first.
        if let Some((frame, _transaction)) = map.host_frame.take() {
            frame.wait();
        }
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

/// `mapSnapshot(map, timeoutMillis, info)`: renders the map offscreen once everything in view has loaded, or when the
/// timeout passes, and returns its pixels: RGBA, opaque, at the size from `mapResize`. **Blocks**: call it off the main
/// thread. `info` gets `[width, height, complete]` (complete 1 if everything had loaded). Null if it can't render.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapSnapshot<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    timeout_millis: jlong,
    info: JIntArray<'caller>,
) -> JByteArray<'caller> {
    env.with_env(|env| -> jni::errors::Result<JByteArray<'caller>> {
        let timeout = std::time::Duration::from_millis(u64::try_from(timeout_millis).unwrap_or(0));
        // SAFETY: live map handle.
        let Ok(snapshot) = unsafe { map(handle) }.map.snapshot(timeout) else { return Ok(JByteArray::null()) };
        let image = &snapshot.image;
        let size = |n: u32| i32::try_from(n).unwrap_or(i32::MAX);
        info.set_region(env, 0, &[size(image.width), size(image.height), i32::from(snapshot.complete)])?;
        env.byte_array_from_slice(&image.rgba)
    })
    .resolve::<ThrowRuntimeExAndDefault>()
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

/// `mapSetLanguage(map, language)`: a BCP 47 tag, or null for no preference (English first).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_monogon_level_internal_Native_mapSetLanguage<'caller>(
    mut env: EnvUnowned<'caller>,
    _class: JClass<'caller>,
    handle: jlong,
    language: JString<'caller>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let language = if language.is_null() { None } else { Some(language.try_to_string(env)?) };
        // SAFETY: live map handle.
        unsafe { map(handle) }.map.set_language(language.as_deref());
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
