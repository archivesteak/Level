//! The C API (`include/level.h`), used by the Swift SDK and by any C/C++ host.
//!
//! Engines and maps are opaque pointers. The host supplies callbacks in [`LvlHost`] for fetching, waking its main
//! thread and (optionally) vsync. Every entry point catches panics; a panic is logged and the call does nothing.
//! The JNI layer (`android/`) mirrors these functions one to one.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{NonNull, null_mut};
use std::sync::Arc;
use std::time::Duration;

use level::{
    BackendChoice, Camera, DVec2, EdgeInsets, Engine, EngineConfig, Event, FetchCompletion, FetchRequest, FetchResult,
    Fetcher, FrameClock, GesturePhase, GpuOptions, LngLat, Map, MapStyle, PlatformGesture, Pointer, RequestId,
    SurfaceSource, TouchEvent, TouchKind, VsyncRequester,
};
use parking_lot::Mutex;

/// A map engine. One per process; see `lvl_engine_new`.
pub struct LvlEngine {
    engine: Engine,
    fetcher: Arc<CFetcher>,
}

/// One map view; see `lvl_map_new`.
pub struct LvlMap {
    map: Map,
}

/// Which graphics API to use.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LvlBackend {
    /// The platform's best: Metal on Apple platforms, Vulkan (else OpenGL ES) on Android.
    Auto = 0,
    Vulkan = 1,
    Gles = 2,
    Metal = 3,
}

/// Callbacks from the engine to the host. They're called from engine threads (never the host's main thread), so they
/// must be thread-safe. `ctx` is passed back to each of them.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LvlHost {
    /// Passed to every callback.
    pub ctx: *mut c_void,
    /// Start fetching `url` (send `Accept-Encoding: gzip`, don't inflate), then call `lvl_fetch_complete` with `id`
    /// from any thread. Higher `priority` is more urgent. Must not block.
    pub fetch: Option<unsafe extern "C" fn(ctx: *mut c_void, id: u64, url: *const c_char, priority: i32)>,
    /// The fetch `id` is no longer needed. Completing it afterwards is allowed.
    pub cancel: Option<unsafe extern "C" fn(ctx: *mut c_void, id: u64)>,
    /// Events are waiting: schedule `lvl_engine_poll_event` on the main thread. Called once per batch.
    pub wake: Option<unsafe extern "C" fn(ctx: *mut c_void)>,
    /// Optional. Asks for one `lvl_engine_vsync` call at the next display refresh (a display link). When null, the
    /// engine paces frames itself.
    pub request_vsync: Option<unsafe extern "C" fn(ctx: *mut c_void)>,
    /// Optional. Called once when the engine is freed, after which no callback runs again. Release `ctx` here.
    pub release: Option<unsafe extern "C" fn(ctx: *mut c_void)>,
}

/// Engine settings for `lvl_engine_new`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LvlEngineConfig {
    /// UTF-8 path of a folder for the tile cache (the OS cache folder), or null for no disk cache.
    pub cache_dir: *const c_char,
    /// Disk cache size cap in bytes; 0 means the default (250 MB).
    pub cache_max_bytes: u64,
    pub backend: LvlBackend,
    pub host: LvlHost,
}

/// Owns the host's callbacks and `ctx`; calls `release` when the last engine reference goes away.
struct HostCallbacks(LvlHost);

// SAFETY: the host promises (see `LvlHost`) that its callbacks and `ctx` may be used from any thread.
unsafe impl Send for HostCallbacks {}
// SAFETY: as above.
unsafe impl Sync for HostCallbacks {}

impl Drop for HostCallbacks {
    fn drop(&mut self) {
        if let Some(release) = self.0.release {
            // SAFETY: the host's callback, called once, last.
            unsafe { release(self.0.ctx) };
        }
    }
}

struct CFetcher {
    host: Arc<HostCallbacks>,
    pending: Mutex<HashMap<RequestId, FetchCompletion>>,
}

impl CFetcher {
    fn complete(&self, id: RequestId, result: FetchResult) {
        if let Some(completion) = self.pending.lock().remove(&id) {
            completion.complete(result);
        }
    }
}

impl Fetcher for CFetcher {
    fn fetch(&self, request: FetchRequest, completion: FetchCompletion) {
        let Some(fetch) = self.host.0.fetch else {
            completion.complete(FetchResult::Failed("the host has no fetch callback".into()));
            return;
        };
        let Ok(url) = CString::new(request.url) else {
            completion.complete(FetchResult::Failed("URL contains a NUL byte".into()));
            return;
        };
        self.pending.lock().insert(request.id, completion);
        // SAFETY: the host's callback; `url` outlives the call.
        unsafe { fetch(self.host.0.ctx, request.id, url.as_ptr(), request.priority) };
    }

    fn cancel(&self, id: RequestId) {
        if let Some(cancel) = self.host.0.cancel {
            // SAFETY: the host's callback.
            unsafe { cancel(self.host.0.ctx, id) };
        }
    }
}

struct CVsync(Arc<HostCallbacks>);

impl VsyncRequester for CVsync {
    fn request_vsync(&self) {
        if let Some(request) = self.0.0.request_vsync {
            // SAFETY: the host's callback.
            unsafe { request(self.0.0.ctx) };
        }
    }
}

/// Routes `log` output to the platform log (os_log on Apple platforms) and logs panics. Idempotent.
fn init_logging() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        #[cfg(target_vendor = "apple")]
        let _ = oslog::OsLogger::new("com.monogon.level").level_filter(log::LevelFilter::Info).init();
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            log::error!("Rust panic: {info}");
            default_hook(info);
        }));
    });
}

/// Runs `f`, turning a panic into `fallback` (the panic hook has already logged it).
fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

/// # Safety
/// `s` must be null or a valid NUL-terminated string.
unsafe fn string(s: *const c_char) -> Option<String> {
    // SAFETY: guaranteed by the caller.
    (!s.is_null()).then(|| unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned())
}

/// Starts an engine. Returns null only if `config` is null. The GPU starts in the background; an event reports
/// `gpu_ready` or `failed`.
///
/// # Safety
/// `config` must be null or point to a valid config whose strings are valid for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_engine_new(config: *const LvlEngineConfig) -> *mut LvlEngine {
    init_logging();
    guard(null_mut(), || {
        // SAFETY: guaranteed by the caller.
        let Some(config) = (unsafe { config.as_ref() }) else { return null_mut() };
        let host = Arc::new(HostCallbacks(config.host));
        let fetcher = Arc::new(CFetcher { host: host.clone(), pending: Mutex::new(HashMap::new()) });
        let mut engine_config = EngineConfig::new(fetcher.clone());
        // SAFETY: guaranteed by the caller.
        engine_config.cache_dir = unsafe { string(config.cache_dir) }.filter(|s| !s.is_empty()).map(Into::into);
        if config.cache_max_bytes > 0 {
            engine_config.cache_max_bytes = config.cache_max_bytes;
        }
        engine_config.gpu = GpuOptions {
            backend: match config.backend {
                LvlBackend::Auto => BackendChoice::Auto,
                LvlBackend::Vulkan => BackendChoice::Vulkan,
                LvlBackend::Gles => BackendChoice::Gles,
                LvlBackend::Metal => BackendChoice::Metal,
            },
            ..GpuOptions::default()
        };
        if config.host.request_vsync.is_some() {
            engine_config.frame_clock = FrameClock::External(Arc::new(CVsync(host.clone())));
        }
        if let Some(wake) = config.host.wake {
            let host = host.clone();
            // SAFETY: the host's callback.
            engine_config.waker = Some(Arc::new(move || unsafe { wake(host.0.ctx) }));
        }
        let engine = Engine::new(engine_config);
        Box::into_raw(Box::new(LvlEngine { engine, fetcher }))
    })
}

/// Stops the engine and frees it. Free its maps first. Blocks until the GPU thread has exited; the host's `release`
/// callback runs before this returns.
///
/// # Safety
/// `engine` must be null or a live engine, not used again afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_engine_free(engine: *mut LvlEngine) {
    guard((), || {
        if !engine.is_null() {
            // SAFETY: guaranteed by the caller.
            drop(unsafe { Box::from_raw(engine) });
        }
    });
}

/// Stops all GPU work until `lvl_engine_resume`; returns once in-flight GPU work has finished. Call it before the app
/// enters the background (iOS forbids GPU work there).
///
/// # Safety
/// `engine` must be a live engine.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_engine_pause(engine: *const LvlEngine) {
    // SAFETY: guaranteed by the caller.
    guard((), || unsafe { &*engine }.engine.pause());
}

/// Resumes after `lvl_engine_pause`.
///
/// # Safety
/// `engine` must be a live engine.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_engine_resume(engine: *const LvlEngine) {
    // SAFETY: guaranteed by the caller.
    guard((), || unsafe { &*engine }.engine.resume());
}

/// Delivers a vsync requested through `LvlHost.request_vsync`. `frame_time_ns` is the display's timestamp for the
/// frame being produced (CADisplayLink's `targetTimestamp`), in nanoseconds of a monotonic clock. Any thread.
///
/// # Safety
/// `engine` must be a live engine.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_engine_vsync(engine: *const LvlEngine, frame_time_ns: u64) {
    // SAFETY: guaranteed by the caller.
    guard((), || unsafe { &*engine }.engine.vsync(frame_time_ns));
}

/// Finishes the fetch `id`. `status` is the HTTP status code, `-1` for a network failure (`body` then holds a UTF-8
/// message) or `-2` if it was cancelled. `body` may be null when `len` is 0. Any thread; the bytes are copied.
///
/// # Safety
/// `engine` must be a live engine; `body` must be null or point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_fetch_complete(
    engine: *const LvlEngine,
    id: u64,
    status: i32,
    body: *const u8,
    len: usize,
) {
    guard((), || {
        let bytes = if body.is_null() || len == 0 {
            Vec::new()
        } else {
            // SAFETY: guaranteed by the caller.
            unsafe { std::slice::from_raw_parts(body, len) }.to_vec()
        };
        let result = match status {
            -2 => FetchResult::Cancelled,
            -1 => FetchResult::Failed(String::from_utf8_lossy(&bytes).into_owned()),
            status => level::fetch::result_from_status(status.clamp(0, i32::from(u16::MAX)) as u16, bytes),
        };
        // SAFETY: guaranteed by the caller.
        unsafe { &*engine }.fetcher.complete(id, result);
    });
}

/// Takes the next pending event as a string `kind\tdetail…` (`gpu_ready\t<backend>\t<adapter>`, `failed\t<message>`,
/// `first_frame\t<map id>`), or null when there are none. Free it with `lvl_string_free`. Call from the main thread
/// after the `wake` callback, until it returns null.
///
/// # Safety
/// `engine` must be a live engine.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_engine_poll_event(engine: *const LvlEngine) -> *mut c_char {
    guard(null_mut(), || {
        // SAFETY: guaranteed by the caller.
        let engine = unsafe { &*engine };
        let Some(event) = engine.engine.poll_event() else { return null_mut() };
        let text = match event {
            Event::GpuReady { backend, adapter } => format!("gpu_ready\t{backend}\t{adapter}"),
            Event::Failed { message } => format!("failed\t{message}"),
            Event::FirstFrame(map) => format!("first_frame\t{}", map.0),
        };
        c_string(&text)
    })
}

/// A string for the host, freed with `lvl_string_free`.
fn c_string(text: &str) -> *mut c_char {
    CString::new(text.replace('\0', " ")).map_or(null_mut(), CString::into_raw)
}

/// Frees a string returned by Level.
///
/// # Safety
/// `s` must be null or a string returned by Level, freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_string_free(s: *mut c_char) {
    if !s.is_null() {
        // SAFETY: guaranteed by the caller.
        drop(unsafe { CString::from_raw(s) });
    }
}

/// Where a map looks.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LvlCamera {
    /// The centre's longitude, degrees east.
    pub lng: f64,
    /// The centre's latitude, degrees north.
    pub lat: f64,
    /// Zoom level: the world is 512 · 2^zoom points wide.
    pub zoom: f64,
    /// Compass direction of the top of the view, degrees clockwise from north.
    pub bearing: f64,
    /// Tilt, degrees from looking straight down.
    pub pitch: f64,
    /// Content insets in points (e.g. under a sheet); the centre is the centre of what's left.
    pub padding_top: f64,
    pub padding_right: f64,
    pub padding_bottom: f64,
    pub padding_left: f64,
}

impl From<LvlCamera> for Camera {
    fn from(c: LvlCamera) -> Self {
        Camera::new(LngLat::new(c.lng, c.lat), c.zoom)
            .with_bearing(c.bearing)
            .with_pitch(c.pitch)
            .with_padding(EdgeInsets::new(c.padding_top, c.padding_right, c.padding_bottom, c.padding_left))
    }
}

impl From<Camera> for LvlCamera {
    fn from(c: Camera) -> Self {
        Self {
            lng: c.center.lng,
            lat: c.center.lat,
            zoom: c.zoom,
            bearing: c.bearing,
            pitch: c.pitch,
            padding_top: c.padding.top,
            padding_right: c.padding.right,
            padding_bottom: c.padding.bottom,
            padding_left: c.padding.left,
        }
    }
}

/// Creates a map looking at `camera` (null: the whole world). It draws nothing until a surface is attached, and only
/// its background until a style is set.
///
/// # Safety
/// `engine` must be a live engine that outlives the map; `camera` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_new(engine: *const LvlEngine, camera: *const LvlCamera) -> *mut LvlMap {
    guard(null_mut(), || {
        // SAFETY: guaranteed by the caller.
        let camera = unsafe { camera.as_ref() }.map_or_else(Camera::default, |c| (*c).into());
        // SAFETY: guaranteed by the caller.
        let map = unsafe { &*engine }.engine.create_map(camera);
        Box::into_raw(Box::new(LvlMap { map }))
    })
}

/// The map's id, as used in events.
///
/// # Safety
/// `map` must be a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_id(map: *const LvlMap) -> u64 {
    // SAFETY: guaranteed by the caller.
    guard(0, || unsafe { &*map }.map.id().0)
}

/// Frees a map, releasing its surface first. Blocks until the GPU thread has let go of it.
///
/// # Safety
/// `map` must be null or a live map, not used again afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_free(map: *mut LvlMap) {
    guard((), || {
        if !map.is_null() {
            // SAFETY: guaranteed by the caller.
            drop(unsafe { Box::from_raw(map) });
        }
    });
}

/// Starts drawing into `native`: a `CAMetalLayer*` on Apple platforms (it's retained), an `ANativeWindow*` on
/// Android (the caller keeps it alive until `lvl_map_surface_detach` returns). `width` × `height` are physical pixels
/// and `scale` is physical pixels per point.
///
/// # Safety
/// `map` must be a live map and `native` a valid object of the platform's type.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_surface_attach(
    map: *const LvlMap,
    native: *mut c_void,
    width: u32,
    height: u32,
    scale: f32,
) {
    guard((), || {
        let Some(native) = NonNull::new(native) else {
            log::error!("lvl_map_surface_attach: null surface");
            return;
        };
        // SAFETY: guaranteed by the caller.
        let Some(source) = (unsafe { surface_source(native) }) else {
            log::error!("lvl_map_surface_attach: surfaces aren't supported on this platform through the C API");
            return;
        };
        // SAFETY: guaranteed by the caller.
        unsafe { &*map }.map.attach_surface(source, width.max(1), height.max(1), scale);
    });
}

/// # Safety
/// `native` must be a live `CAMetalLayer`.
#[cfg(target_vendor = "apple")]
#[allow(clippy::unnecessary_wraps)]
unsafe fn surface_source(native: NonNull<c_void>) -> Option<SurfaceSource> {
    // SAFETY: guaranteed by the caller.
    Some(unsafe { SurfaceSource::metal_layer(native) })
}

/// # Safety
/// `native` must be an `ANativeWindow` kept alive until the surface is detached.
#[cfg(target_os = "android")]
#[allow(clippy::unnecessary_wraps)]
unsafe fn surface_source(native: NonNull<c_void>) -> Option<SurfaceSource> {
    use raw_window_handle::{AndroidDisplayHandle, AndroidNdkWindowHandle, RawDisplayHandle, RawWindowHandle};
    let window = RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(native));
    let display = RawDisplayHandle::Android(AndroidDisplayHandle::new());
    // SAFETY: guaranteed by the caller.
    Some(unsafe { SurfaceSource::raw(display, window) })
}

/// Other platforms embed maps through the Rust API (`SurfaceSource::window`).
#[cfg(not(any(target_vendor = "apple", target_os = "android")))]
unsafe fn surface_source(_native: NonNull<c_void>) -> Option<SurfaceSource> {
    None
}

/// The surface changed size or scale (rotation, split view).
///
/// # Safety
/// `map` must be a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_surface_resize(map: *const LvlMap, width: u32, height: u32, scale: f32) {
    // SAFETY: guaranteed by the caller.
    guard((), || unsafe { &*map }.map.resize(width.max(1), height.max(1), scale));
}

/// Stops drawing and releases the surface. Blocks until the GPU thread has let go of it.
///
/// # Safety
/// `map` must be a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_surface_detach(map: *const LvlMap) {
    // SAFETY: guaranteed by the caller.
    guard((), || unsafe { &*map }.map.detach_surface());
}

/// Sets the colour drawn behind everything (sRGB components, 0–1).
///
/// # Safety
/// `map` must be a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_set_background(map: *const LvlMap, r: f32, g: f32, b: f32, a: f32) {
    // SAFETY: guaranteed by the caller.
    guard((), || unsafe { &*map }.map.set_background([r, g, b, a]));
}

/// A style that ships with Level.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LvlStyle {
    /// Level Light: a quiet, neutral base map (OpenFreeMap's OpenMapTiles).
    Light = 0,
}

/// Shows a built-in style. Tiles of the previous style stop loading at once.
///
/// # Safety
/// `map` must be a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_set_style_builtin(map: *const LvlMap, style: LvlStyle) {
    let style = match style {
        LvlStyle::Light => MapStyle::light(),
    };
    // SAFETY: guaranteed by the caller.
    guard((), || unsafe { &*map }.map.set_style(style));
}

/// Shows a Level Style document (JSONC, UTF-8; `docs/STYLE.md`) in its base palette. Returns false when the document
/// has errors: the map keeps its style and, if `error` isn't null, `*error` gets every problem found, with lines and
/// hints (free it with `lvl_string_free`). On success `*error` is set to null. Warnings don't fail.
///
/// # Safety
/// `map` must be a live map; `jsonc` null (an error) or a valid NUL-terminated string; `error` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_set_style_json(
    map: *const LvlMap,
    jsonc: *const c_char,
    error: *mut *mut c_char,
) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let result = match unsafe { string(jsonc) } {
            Some(text) => MapStyle::from_jsonc(&text).map_err(|e| e.to_string()),
            None => Err("no style document (null)".to_owned()),
        };
        // SAFETY: guaranteed by the caller.
        let error = unsafe { error.as_mut() };
        match result {
            Ok(style) => {
                // SAFETY: guaranteed by the caller.
                unsafe { &*map }.map.set_style(style);
                if let Some(error) = error {
                    *error = null_mut();
                }
                true
            }
            Err(message) => {
                if let Some(error) = error {
                    *error = c_string(&message);
                }
                false
            }
        }
    })
}

/// Shows the style in theme `theme` (UTF-8), or its base palette when `theme` is null (unknown names show the base
/// palette too). When `animated`, every colour cross-fades over the style's `transition`. Geometry isn't rebuilt.
///
/// # Safety
/// `map` must be a live map; `theme` null or a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_set_theme(map: *const LvlMap, theme: *const c_char, animated: bool) {
    guard((), || {
        // SAFETY: guaranteed by the caller.
        let theme = unsafe { string(theme) };
        // SAFETY: guaranteed by the caller.
        unsafe { &*map }.map.set_theme(theme.as_deref(), animated);
    });
}

/// Writes the camera as of the last frame to `out`. Returns false (and leaves `out` alone) if `out` is null.
///
/// # Safety
/// `map` must be a live map; `out` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_camera(map: *const LvlMap, out: *mut LvlCamera) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let Some(out) = (unsafe { out.as_mut() }) else { return false };
        // SAFETY: guaranteed by the caller.
        *out = unsafe { &*map }.map.camera().into();
        true
    })
}

/// Moves the camera at once, stopping any animation or momentum. Out-of-range values are clamped.
///
/// # Safety
/// `map` must be a live map; `camera` must be null (ignored) or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_jump_to(map: *const LvlMap, camera: *const LvlCamera) {
    guard((), || {
        // SAFETY: guaranteed by the caller.
        if let Some(camera) = unsafe { camera.as_ref() } {
            // SAFETY: guaranteed by the caller.
            unsafe { &*map }.map.jump_to((*camera).into());
        }
    });
}

/// Zooms by `delta` levels around (`x`, `y`) in points, for a mouse wheel or trackpad. `animated` suits wheel notches
/// (quick notches add up); trackpads pass false with small deltas.
///
/// # Safety
/// `map` must be a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_scroll_zoom(map: *const LvlMap, delta: f64, x: f64, y: f64, animated: bool) {
    // SAFETY: guaranteed by the caller.
    guard((), || unsafe { &*map }.map.scroll_zoom(delta, x, y, animated));
}

/// What a touch event reports (Android's `MotionEvent` actions).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LvlTouchKind {
    /// The first pointer went down.
    Down = 0,
    /// Another pointer went down.
    PointerDown = 1,
    /// Pointers moved.
    Move = 2,
    /// A pointer went up while others stay.
    PointerUp = 3,
    /// The last pointer went up.
    Up = 4,
    /// The gesture was taken away.
    Cancel = 5,
}

/// One pointer: a stable id while it's down, and its position in points from the map's top-left.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LvlPointer {
    pub id: u32,
    pub x: f64,
    pub y: f64,
}

/// Feeds a raw touch event to the map's gesture recogniser (hosts without platform recognisers). `pointers` lists
/// every pointer that's down, including one going up. `history_count` older samples (moves only) have their times in
/// `history_times_ns` and `count` positions each in `history_pointers`, oldest first. Times are `lvl_clock_now_ns`.
///
/// # Safety
/// `map` must be a live map; `pointers` must hold `count` entries, `history_times_ns` `history_count` and
/// `history_pointers` `history_count · count` (each may be null when its count is 0).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn lvl_map_touch(
    map: *const LvlMap,
    kind: LvlTouchKind,
    time_ns: u64,
    action_pointer_id: u32,
    pointers: *const LvlPointer,
    count: usize,
    history_times_ns: *const u64,
    history_count: usize,
    history_pointers: *const LvlPointer,
) {
    guard((), || {
        // SAFETY: guaranteed by the caller.
        let slice = |ptr: *const LvlPointer, len: usize| unsafe { slice_or_empty(ptr, len) };
        let convert = |p: &LvlPointer| Pointer::new(p.id, p.x, p.y);
        let pointers: Vec<Pointer> = slice(pointers, count).iter().map(convert).collect();
        let history_count = if history_pointers.is_null() { 0 } else { history_count };
        // SAFETY: guaranteed by the caller.
        let times = unsafe { slice_or_empty(history_times_ns, history_count) };
        let history: Vec<Pointer> =
            slice(history_pointers, times.len().saturating_mul(pointers.len())).iter().map(convert).collect();
        let kind = match kind {
            LvlTouchKind::Down => TouchKind::Down,
            LvlTouchKind::PointerDown => TouchKind::PointerDown,
            LvlTouchKind::Move => TouchKind::Move,
            LvlTouchKind::PointerUp => TouchKind::PointerUp,
            LvlTouchKind::Up => TouchKind::Up,
            LvlTouchKind::Cancel => TouchKind::Cancel,
        };
        let event = TouchEvent::new(kind, time_ns, action_pointer_id, &pointers).with_history(times, &history);
        // SAFETY: guaranteed by the caller.
        unsafe { &*map }.map.touch(&event);
    });
}

/// # Safety
/// `ptr` must be null or point to `len` readable values.
unsafe fn slice_or_empty<'a, T>(ptr: *const T, len: usize) -> &'a [T] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: guaranteed by the caller.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

/// Which platform recogniser a gesture callback comes from (UIKit's).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LvlGestureKind {
    /// A finger touched the map (`touchesBegan`): stops animations and momentum. Uses `x`, `y`.
    TouchDown = 0,
    /// `UIPanGestureRecognizer`: `x`, `y` (location), `tx`, `ty` (translation), `vx`, `vy` (velocity, points/s).
    Pan = 1,
    /// `UIPinchGestureRecognizer`: `x`, `y`, `value` (scale), `vx` (velocity, scale/s).
    Pinch = 2,
    /// `UIRotationGestureRecognizer`: `x`, `y`, `value` (rotation, radians, clockwise), `vx` (velocity).
    Rotate = 3,
    /// Two-finger vertical pan: `ty` (translation, down positive).
    Pitch = 4,
    /// Double-tap-and-drag zoom: `x`, `y` (the finger).
    OneFingerZoom = 5,
    /// `UITapGestureRecognizer` fired: `x`, `y`, `taps`, `touches`.
    Tap = 6,
    /// `UILongPressGestureRecognizer`: `x`, `y`.
    LongPress = 7,
}

/// A recogniser's state.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LvlGesturePhase {
    Began = 0,
    Changed = 1,
    /// Finished normally; momentum may follow.
    Ended = 2,
    /// Cancelled or failed; no momentum.
    Cancelled = 3,
}

/// A platform gesture callback. Which fields matter depends on `kind` (see `LvlGestureKind`); the rest are ignored.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LvlGesture {
    pub kind: LvlGestureKind,
    pub phase: LvlGesturePhase,
    pub x: f64,
    pub y: f64,
    pub tx: f64,
    pub ty: f64,
    pub vx: f64,
    pub vy: f64,
    pub value: f64,
    pub taps: u8,
    pub touches: u8,
}

impl From<&LvlGesture> for PlatformGesture {
    fn from(g: &LvlGesture) -> Self {
        let phase = match g.phase {
            LvlGesturePhase::Began => GesturePhase::Began,
            LvlGesturePhase::Changed => GesturePhase::Changed,
            LvlGesturePhase::Ended => GesturePhase::Ended,
            LvlGesturePhase::Cancelled => GesturePhase::Cancelled,
        };
        let location = DVec2::new(g.x, g.y);
        match g.kind {
            LvlGestureKind::TouchDown => PlatformGesture::TouchDown { location },
            LvlGestureKind::Pan => PlatformGesture::Pan {
                phase,
                location,
                translation: DVec2::new(g.tx, g.ty),
                velocity: DVec2::new(g.vx, g.vy),
            },
            LvlGestureKind::Pinch => PlatformGesture::Pinch { phase, location, scale: g.value, velocity: g.vx },
            LvlGestureKind::Rotate => PlatformGesture::Rotate { phase, location, rotation: g.value, velocity: g.vx },
            LvlGestureKind::Pitch => PlatformGesture::Pitch { phase, translation: g.ty },
            LvlGestureKind::OneFingerZoom => PlatformGesture::OneFingerZoom { phase, location },
            LvlGestureKind::Tap => PlatformGesture::Tap { location, taps: g.taps, touches: g.touches },
            LvlGestureKind::LongPress => PlatformGesture::LongPress { phase, location },
        }
    }
}

/// Feeds a platform gesture recogniser's callback to the map (iOS). `time_ns` is `lvl_clock_now_ns` at the callback.
///
/// # Safety
/// `map` must be a live map; `gesture` must be null (ignored) or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_gesture(map: *const LvlMap, gesture: *const LvlGesture, time_ns: u64) {
    guard((), || {
        // SAFETY: guaranteed by the caller.
        if let Some(gesture) = unsafe { gesture.as_ref() } {
            // SAFETY: guaranteed by the caller.
            unsafe { &*map }.map.platform_gesture(gesture.into(), time_ns);
        }
    });
}

/// Now, in nanoseconds of the clock every Level timestamp uses (`CLOCK_UPTIME_RAW` on Apple platforms,
/// `CLOCK_MONOTONIC` on Android, the same clock as `MotionEvent` times).
#[unsafe(no_mangle)]
pub extern "C" fn lvl_clock_now_ns() -> u64 {
    level::clock::now_ns()
}

/// Pixels from `lvl_map_snapshot`. Free with `lvl_image_free`.
#[repr(C)]
#[derive(Debug)]
pub struct LvlImage {
    pub width: u32,
    pub height: u32,
    /// `width · height · 4` bytes, RGBA, top row first.
    pub rgba: *mut u8,
    pub len: usize,
    /// Everything in view had loaded (false: the timeout came first).
    pub complete: bool,
}

/// Renders the map offscreen once everything in view has loaded, or after `timeout_ms`, and writes the pixels to
/// `out`. **Blocks**; don't call it on the main thread of an app. Works without a surface once the map has a size
/// (`lvl_map_surface_resize`). Returns false on failure (the reason is logged) and leaves `out` alone.
///
/// # Safety
/// `map` must be a live map; `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_snapshot(map: *const LvlMap, timeout_ms: u32, out: *mut LvlImage) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let Some(out) = (unsafe { out.as_mut() }) else { return false };
        // SAFETY: guaranteed by the caller.
        match unsafe { &*map }.map.snapshot(Duration::from_millis(u64::from(timeout_ms))) {
            Ok(snapshot) => {
                let rgba = Box::into_raw(snapshot.image.rgba.into_boxed_slice());
                *out = LvlImage {
                    width: snapshot.image.width,
                    height: snapshot.image.height,
                    rgba: rgba.cast(),
                    len: rgba.len(),
                    complete: snapshot.complete,
                };
                true
            }
            Err(message) => {
                log::error!("lvl_map_snapshot: {message}");
                false
            }
        }
    })
}

/// Frees the pixels of an image from `lvl_map_snapshot` and clears it.
///
/// # Safety
/// `image` must be null or an image filled by `lvl_map_snapshot`, freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_image_free(image: *mut LvlImage) {
    guard((), || {
        // SAFETY: guaranteed by the caller.
        let Some(image) = (unsafe { image.as_mut() }) else { return };
        if !image.rgba.is_null() {
            // SAFETY: made by `Box::into_raw` of a boxed slice of `len` bytes in `lvl_map_snapshot`.
            drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(image.rgba, image.len)) });
        }
        image.rgba = null_mut();
        image.len = 0;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static RELEASED: AtomicUsize = AtomicUsize::new(0);
    static WOKEN: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn wake(_ctx: *mut c_void) {
        WOKEN.fetch_add(1, Ordering::SeqCst);
    }

    unsafe extern "C" fn release(_ctx: *mut c_void) {
        RELEASED.fetch_add(1, Ordering::SeqCst);
    }

    /// Calls every function once (the plan's per-platform smoke test), without a GPU surface.
    #[test]
    fn smoke() {
        let config = LvlEngineConfig {
            cache_dir: null_mut(),
            cache_max_bytes: 0,
            backend: LvlBackend::Auto,
            host: LvlHost {
                ctx: null_mut(),
                fetch: None,
                cancel: None,
                wake: Some(wake),
                request_vsync: None,
                release: Some(release),
            },
        };
        // SAFETY: valid config; every handle below is live when used and freed once.
        unsafe {
            assert!(!CStr::from_ptr(crate::lvl_version()).to_bytes().is_empty());
            assert!(lvl_engine_new(std::ptr::null()).is_null());
            let engine = lvl_engine_new(&config);
            assert!(!engine.is_null());
            let start = LvlCamera { lng: -122.68, lat: 45.52, zoom: 14.0, bearing: 30.0, ..LvlCamera::default() };
            let map = lvl_map_new(engine, &start);
            assert_ne!(lvl_map_id(map), 0);
            let mut camera = LvlCamera::default();
            assert!(lvl_map_camera(map, &mut camera));
            assert_eq!(camera, start);
            assert!(!lvl_map_camera(map, null_mut()));
            let world = lvl_map_new(engine, std::ptr::null());
            assert!(lvl_map_camera(world, &mut camera));
            assert_eq!(camera.zoom, 0.0);
            lvl_map_free(world);

            lvl_map_set_background(map, 0.2, 0.3, 0.4, 1.0);
            let mut error: *mut c_char = null_mut();
            let broken =
                c"{ \"version\": 1, \"layers\": [{ \"id\": \"x\", \"type\": \"fill\", \"color\": \"@nope\" }] }";
            assert!(!lvl_map_set_style_json(map, broken.as_ptr(), &mut error));
            let message = CStr::from_ptr(error).to_str().unwrap().to_owned();
            lvl_string_free(error);
            assert!(message.contains("nope"), "{message}");
            assert!(!lvl_map_set_style_json(map, std::ptr::null(), null_mut()));
            let themed = c"{ \"version\": 1, \"colors\": { \"land\": \"#ffffff\" }, \"themes\": { \"dark\": { \"land\": \"#000000\" } },
                \"layers\": [{ \"id\": \"land\", \"type\": \"background\", \"color\": \"@land\" }] }";
            assert!(lvl_map_set_style_json(map, themed.as_ptr(), &mut error));
            assert!(error.is_null());
            lvl_map_set_theme(map, c"dark".as_ptr(), true);
            lvl_map_set_theme(map, std::ptr::null(), false);
            lvl_map_set_style_builtin(map, LvlStyle::Light);
            lvl_map_surface_resize(map, 64, 48, 2.0);
            let moved = LvlCamera { padding_bottom: 10.0, ..start };
            lvl_map_jump_to(map, &moved);
            lvl_map_jump_to(map, std::ptr::null());
            assert!(lvl_map_camera(map, &mut camera));
            assert_eq!(camera, moved);
            let now = lvl_clock_now_ns();
            assert!(now > 0 && lvl_clock_now_ns() >= now);
            let finger = [LvlPointer { id: 3, x: 10.0, y: 12.0 }];
            let history = [LvlPointer { id: 3, x: 9.0, y: 11.0 }];
            lvl_map_touch(map, LvlTouchKind::Down, now, 3, finger.as_ptr(), 1, std::ptr::null(), 0, std::ptr::null());
            lvl_map_touch(map, LvlTouchKind::Move, now + 1, 3, finger.as_ptr(), 1, &now, 1, history.as_ptr());
            lvl_map_touch(map, LvlTouchKind::Up, now + 2, 3, finger.as_ptr(), 1, std::ptr::null(), 5, std::ptr::null());
            let tap = LvlGesture {
                kind: LvlGestureKind::Tap,
                phase: LvlGesturePhase::Ended,
                x: 5.0,
                y: 5.0,
                tx: 0.0,
                ty: 0.0,
                vx: 0.0,
                vy: 0.0,
                value: 0.0,
                taps: 1,
                touches: 1,
            };
            lvl_map_gesture(map, &tap, now + 3);
            lvl_map_gesture(map, std::ptr::null(), now + 4);
            lvl_map_scroll_zoom(map, 0.5, 32.0, 24.0, false);
            let mut image = LvlImage { width: 0, height: 0, rgba: null_mut(), len: 0, complete: true };
            // Without a fetcher nothing loads: the snapshot times out, showing the background.
            let snapped = lvl_map_snapshot(map, 200, &mut image);
            assert!(!lvl_map_snapshot(map, 0, null_mut()));
            lvl_map_surface_detach(map);
            lvl_engine_pause(engine);
            lvl_engine_resume(engine);
            lvl_engine_vsync(engine, 1);
            lvl_fetch_complete(engine, 99, 200, b"x".as_ptr(), 1); // unknown ids are ignored
            // The GPU comes up (or fails) in the background; either way exactly one event arrives.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let event = loop {
                let event = lvl_engine_poll_event(engine);
                if !event.is_null() {
                    break event;
                }
                assert!(std::time::Instant::now() < deadline, "no GPU event");
                std::thread::sleep(std::time::Duration::from_millis(10));
            };
            let text = CStr::from_ptr(event).to_str().unwrap().to_owned();
            lvl_string_free(event);
            assert!(text.starts_with("gpu_ready\t") || text.starts_with("failed\t"), "{text}");
            assert!(WOKEN.load(Ordering::SeqCst) >= 1);
            if text.starts_with("gpu_ready\t") {
                assert!(snapped);
                assert_eq!((image.width, image.height, image.len, image.complete), (64, 48, 64 * 48 * 4, false));
                let pixels = std::slice::from_raw_parts(image.rgba, image.len);
                // 0.2, 0.3, 0.4 × 255 = 51, 76.5, 102: the GPU may round the half either way.
                let background = |p: &[u8]| p[0] == 51 && (76..=77).contains(&p[1]) && p[2] == 102 && p[3] == 255;
                assert!(pixels.chunks_exact(4).all(background), "the background colour, got {:?}", &pixels[..4]);
            }
            lvl_image_free(&mut image);
            assert!(image.rgba.is_null());
            lvl_image_free(&mut image);
            lvl_image_free(null_mut());
            lvl_map_free(map);
            lvl_engine_free(engine);
            lvl_string_free(null_mut());
            lvl_map_free(null_mut());
            lvl_engine_free(null_mut());
        }
        assert_eq!(RELEASED.load(Ordering::SeqCst), 1);
    }
}
