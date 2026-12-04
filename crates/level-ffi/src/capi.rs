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
    BackendChoice, Camera, DVec2, EdgeInsets, Engine, EngineConfig, FetchCompletion, FetchRequest, FetchResult,
    Fetcher, FrameClock, GesturePhase, GpuOptions, IconImage, LngLat, Map, MapStyle, PlatformGesture, Pointer,
    RequestId, SurfaceSource, TouchEvent, TouchKind, VectorIcon, VectorPath, VectorStroke, VsyncRequester,
};
use parking_lot::Mutex;

mod camera;
mod location;
mod markers;
mod query;

pub use camera::*;
pub use location::*;
pub use markers::*;
pub use query::*;

mod style;
pub use style::*;

mod feature_state;
pub use feature_state::*;

/// A map engine. One per process; see `lvl_engine_new`.
pub struct LvlEngine {
    engine: Engine,
    fetcher: Arc<CFetcher>,
}

/// One map view; see `lvl_map_new`.
pub struct LvlMap {
    map: Map,
    /// A host frame being drawn (`lvl_map_host_frame_begin`).
    #[cfg(target_vendor = "apple")]
    host_frame: parking_lot::Mutex<Option<level::HostFrame>>,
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

/// Frees what can be had again: built tiles no map's view needs, and GPU buffers left empty. Maps keep what they
/// show. Call it on memory warnings (`UIApplication.didReceiveMemoryWarningNotification`). Any thread.
///
/// # Safety
/// `engine` must be a live engine.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_engine_trim(engine: *const LvlEngine) {
    // SAFETY: guaranteed by the caller.
    guard((), || unsafe { &*engine }.engine.trim());
}

/// Whether the device has a network (online until told otherwise). Offline, the engine doesn't wake up to retry what
/// failed to load; back online, it retries all of it at once rather than when its backoff runs out. Report it from
/// `NWPathMonitor`. Any thread.
///
/// # Safety
/// `engine` must be a live engine.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_engine_set_online(engine: *const LvlEngine, online: bool) {
    // SAFETY: guaranteed by the caller.
    guard((), || unsafe { &*engine }.engine.set_online(online));
}

/// Sets the memory for built tiles across every map (64 MB unless set): tiles in view always stay, and others are
/// kept, least recently used first, up to this. Low-RAM devices do with 24 MB. Any thread.
///
/// # Safety
/// `engine` must be a live engine.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_engine_set_tile_cache_bytes(engine: *const LvlEngine, bytes: u64) {
    // SAFETY: guaranteed by the caller.
    guard((), || unsafe { &*engine }.engine.set_tile_cache_bytes(bytes));
}

/// What the engine's caches hold, as of its last frame, in bytes: built tiles across every map, the GPU buffers their
/// geometry lives in, and that geometry (counted in `tiles` too: tiles take `tiles - geometry + geometry_buffers` in
/// all). Any thread.
///
/// # Safety
/// `engine` must be a live engine, and `tiles`, `geometry_buffers` and `geometry` valid to write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_engine_memory(
    engine: *const LvlEngine,
    tiles: *mut u64,
    geometry_buffers: *mut u64,
    geometry: *mut u64,
) {
    // SAFETY: guaranteed by the caller.
    let memory = guard(level::MemoryUse::default(), || unsafe { &*engine }.engine.memory());
    // SAFETY: guaranteed by the caller.
    unsafe {
        *tiles = memory.tiles;
        *geometry_buffers = memory.geometry_buffers;
        *geometry = memory.geometry;
    }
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

/// Takes the next pending event as a JSON object, or null when there are none. Free it with `lvl_string_free`. Call
/// from the main thread after the `wake` callback, until it returns null.
///
/// Every event has a `type`, and map events a `map` (the id from `lvl_map_id`):
///
/// - `gpu_ready`: `backend`, `adapter`
/// - `failed`: `message`
/// - `first_frame`: `map`
/// - `camera_changed`: `map`, `reason` (`gesture`, `animation` or `api`); at most one per map per frame
/// - `camera_idle`: `map`
/// - `click`, `long_press`: `map`, `x`, `y` (logical px), and `lng`, `lat` unless above the horizon
/// - `marker_click`: `map`, `marker` (the id from `lvl_map_add_marker`)
/// - `source_error`: `map`, `source` (the source's id), `message`
///
/// # Safety
/// `engine` must be a live engine.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_engine_poll_event(engine: *const LvlEngine) -> *mut c_char {
    guard(null_mut(), || {
        // SAFETY: guaranteed by the caller.
        let engine = unsafe { &*engine };
        let Some(event) = engine.engine.poll_event() else { return null_mut() };
        c_string(&crate::json::event(&event))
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

/// Reports `result` through `error` (when it isn't null): null on success, the message (free it with
/// `lvl_string_free`) on failure. Returns whether it succeeded.
///
/// # Safety
/// `error` must be null or writable.
unsafe fn report<E: std::fmt::Display>(result: Result<(), E>, error: *mut *mut c_char) -> bool {
    // SAFETY: guaranteed by the caller.
    let slot = unsafe { error.as_mut() };
    match result {
        Ok(()) => {
            if let Some(slot) = slot {
                *slot = null_mut();
            }
            true
        }
        Err(e) => {
            if let Some(slot) = slot {
                *slot = c_string(&e.to_string());
            }
            false
        }
    }
}

/// # Safety
/// `data` must be null (only with `len` 0) or point to `len` readable bytes.
unsafe fn bytes<'a>(data: *const u8, len: usize) -> &'a [u8] {
    if data.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: guaranteed by the caller.
        unsafe { std::slice::from_raw_parts(data, len) }
    }
}

/// `0xRRGGBBAA` as RGBA bytes.
fn rgba(color: u32) -> [u8; 4] {
    color.to_be_bytes()
}

/// Adds a font file (TrueType or OpenType; the first face of a collection) for every map, and returns its full name
/// ("Family Style"; free it with `lvl_string_free`), which styles name in their `fonts` stacks. A font with the name
/// of one already added, the built-in Noto Sans included, replaces it. Returns null when the data isn't a usable font,
/// with the reason in `*error` (if `error` isn't null). The bytes are copied.
///
/// # Safety
/// `engine` must be a live engine; `data` must point to `len` readable bytes; `error` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_engine_add_font(
    engine: *const LvlEngine,
    data: *const u8,
    len: usize,
    error: *mut *mut c_char,
) -> *mut c_char {
    guard(null_mut(), || {
        // SAFETY: guaranteed by the caller.
        let (engine, data) = (unsafe { &*engine }, unsafe { bytes(data, len) });
        let mut name = None;
        let result = engine.engine.add_font(data.to_vec()).map(|added| name = Some(added));
        // SAFETY: guaranteed by the caller.
        unsafe { report(result, error) };
        name.map_or(null_mut(), |name| c_string(&name))
    })
}

/// The full names of the fonts styles can use, one per line: the built-in Noto Sans Regular, Medium and Bold, then
/// the fonts added. Free it with `lvl_string_free`.
///
/// # Safety
/// `engine` must be a live engine.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_engine_fonts(engine: *const LvlEngine) -> *mut c_char {
    // SAFETY: guaranteed by the caller.
    guard(null_mut(), || c_string(&unsafe { &*engine }.engine.fonts().join("\n")))
}

/// An image for an icon.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LvlIconImage {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width × height` RGBA8 pixels, row by row from the top.
    pub pixels: *const u8,
    /// Whether the colours are already multiplied by alpha (`CGImage`s drawn into a premultiplied context are).
    pub premultiplied: bool,
    /// Image pixels per point: 2 for an image made for a 2× screen.
    pub pixel_ratio: f32,
}

/// Registers an image as the icon `name` (UTF-8), replacing any icon of that name, for every map; a style shows it
/// with `"icon": "'name'"`. An SDF icon keeps only the image's shape (its alpha), which the style tints with
/// `icon_color`. The pixels are copied. Returns false with the reason in `*error` (if `error` isn't null) when the
/// image is invalid or too large.
///
/// # Safety
/// `engine` must be a live engine; `name` a valid NUL-terminated string; `image` valid, with `pixels` pointing to
/// `width × height × 4` readable bytes; `error` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_engine_add_icon(
    engine: *const LvlEngine,
    name: *const c_char,
    image: *const LvlIconImage,
    sdf: bool,
    error: *mut *mut c_char,
) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let (engine, name, image) = (unsafe { &*engine }, unsafe { string(name) }, unsafe { image.as_ref() });
        let result = match (name, image) {
            (Some(name), Some(image)) => {
                let len = (image.width as usize).saturating_mul(image.height as usize).saturating_mul(4);
                let icon = IconImage {
                    width: image.width,
                    height: image.height,
                    // SAFETY: guaranteed by the caller.
                    pixels: unsafe { bytes(image.pixels, len) },
                    premultiplied: image.premultiplied,
                    pixel_ratio: image.pixel_ratio,
                };
                engine.engine.add_icon(&name, &icon, sdf).map_err(|e| e.to_string())
            }
            _ => Err("no icon name or image (null)".to_owned()),
        };
        // SAFETY: guaranteed by the caller.
        unsafe { report(result, error) }
    })
}

/// One path of a vector icon.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LvlIconPath {
    /// SVG path data (`d`, UTF-8), in view box coordinates.
    pub data: *const c_char,
    /// Fill colour, `0xRRGGBBAA`; ignored unless `filled`.
    pub fill: u32,
    pub filled: bool,
    /// Fill with the even-odd rule instead of non-zero.
    pub even_odd: bool,
    /// Outline colour, `0xRRGGBBAA`.
    pub stroke: u32,
    /// Outline width in view box units; 0 draws no outline.
    pub stroke_width: f32,
    /// Round outline caps and joins, instead of butt caps and miter joins.
    pub stroke_round: bool,
}

/// Registers SVG path data as the icon `name` (UTF-8), replacing any icon of that name, for every map: `count`
/// `paths`, bottom to top, in the view box `view_box` (`[min_x, min_y, width, height]`) stretched over `width` ×
/// `height` points. It's drawn at the scale of the densest screen a map has shown on, and again when a map shows on a
/// denser one. Returns false with the reason in `*error` (if `error` isn't null) when a size is not positive, path data
/// doesn't parse, or the icon is too large.
///
/// # Safety
/// `engine` must be a live engine; `name` a valid NUL-terminated string; `view_box` 4 readable floats; `paths` `count`
/// valid paths whose `data` are valid NUL-terminated strings; `error` null or writable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn lvl_engine_add_vector_icon(
    engine: *const LvlEngine,
    name: *const c_char,
    width: f32,
    height: f32,
    view_box: *const f32,
    paths: *const LvlIconPath,
    count: usize,
    sdf: bool,
    error: *mut *mut c_char,
) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let (engine, name) = (unsafe { &*engine }, unsafe { string(name) });
        let paths: &[LvlIconPath] = if paths.is_null() || count == 0 {
            &[]
        } else {
            // SAFETY: guaranteed by the caller.
            unsafe { std::slice::from_raw_parts(paths, count) }
        };
        let result = match (name, view_box.is_null()) {
            (Some(name), false) => {
                // SAFETY: guaranteed by the caller.
                let view_box = unsafe { std::slice::from_raw_parts(view_box, 4) };
                let icon = VectorIcon {
                    size_dp: [width, height],
                    view_box: [view_box[0], view_box[1], view_box[2], view_box[3]],
                    paths: paths
                        .iter()
                        .map(|path| VectorPath {
                            // SAFETY: guaranteed by the caller.
                            data: unsafe { string(path.data) }.unwrap_or_default(),
                            fill: path.filled.then(|| rgba(path.fill)),
                            even_odd: path.even_odd,
                            stroke: (path.stroke_width > 0.0).then(|| VectorStroke {
                                color: rgba(path.stroke),
                                width: path.stroke_width,
                                round: path.stroke_round,
                            }),
                        })
                        .collect(),
                };
                engine.engine.add_vector_icon(&name, icon, sdf).map_err(|e| e.to_string())
            }
            _ => Err("no icon name or view box (null)".to_owned()),
        };
        // SAFETY: guaranteed by the caller.
        unsafe { report(result, error) }
    })
}

/// Registers an SVG document (`len` bytes of UTF-8) as the icon `name`, replacing any icon of that name, for every map:
/// anything SVG draws except text (convert it to paths) and embedded raster images. Its size is `width` × `height`
/// points, or the document's own size when both are 0. Drawn at the scale of the densest screen a map has shown on.
/// Returns false with the reason in `*error` (if `error` isn't null) when the document can't be read, or Level was
/// built without SVG support (the `svg` feature).
///
/// # Safety
/// `engine` must be a live engine; `name` a valid NUL-terminated string; `svg` `len` readable bytes; `error` null or
/// writable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn lvl_engine_add_svg_icon(
    engine: *const LvlEngine,
    name: *const c_char,
    svg: *const u8,
    len: usize,
    width: f32,
    height: f32,
    sdf: bool,
    error: *mut *mut c_char,
) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let (engine, name, svg) = (unsafe { &*engine }, unsafe { string(name) }, unsafe { bytes(svg, len) });
        let size = (width != 0.0 || height != 0.0).then_some([width, height]);
        let result = match name {
            #[cfg(feature = "svg")]
            Some(name) => engine.engine.add_svg_icon(&name, svg, size, sdf).map_err(|e| e.to_string()),
            #[cfg(not(feature = "svg"))]
            Some(_) => {
                let _ = (engine, svg, size, sdf);
                Err("this build of Level has no SVG support (the `svg` feature)".to_owned())
            }
            None => Err("no icon name (null)".to_owned()),
        };
        // SAFETY: guaranteed by the caller.
        unsafe { report(result, error) }
    })
}

/// Removes the icon `name` (UTF-8). Returns whether there was one.
///
/// # Safety
/// `engine` must be a live engine; `name` null or a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_engine_remove_icon(engine: *const LvlEngine, name: *const c_char) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let (engine, name) = (unsafe { &*engine }, unsafe { string(name) });
        name.is_some_and(|name| engine.engine.remove_icon(&name))
    })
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
        Box::into_raw(Box::new(LvlMap {
            map,
            #[cfg(target_vendor = "apple")]
            host_frame: parking_lot::Mutex::new(None),
        }))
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

/// Whether the map's frames can go into the host's own frames (`lvl_map_set_host_paced`): on a `CAMetalLayer`, once
/// it's attached.
///
/// # Safety
/// `map` must be a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_can_present_with_host(map: *const LvlMap) -> bool {
    // SAFETY: guaranteed by the caller.
    guard(false, || cfg!(target_vendor = "apple") && unsafe { &*map }.map.can_present_with_host())
}

/// Hands the map's frame pacing to the host (`true`), or back to the engine (`false`, the default).
///
/// A host-paced map draws only when the host asks (`lvl_map_host_frame_begin`, in each of its display-link frames),
/// and its frames reach the screen in the same Core Animation transaction as the host's views: views placed with
/// `lvl_map_marker_layout` for the same time move exactly with the map. It sends a `frame_wanted` event when it needs a
/// frame. Its latency is then the UI's, so hosts pace a map only while it shows views.
///
/// # Safety
/// `map` must be a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_set_host_paced(map: *const LvlMap, host_paced: bool) {
    // SAFETY: guaranteed by the caller.
    guard((), || unsafe { &*map }.map.set_host_paced(host_paced));
}

/// Starts drawing a host-paced map's frame for the host's display-link frame at `frame_time_ns` (the link's target
/// time, as `lvl_engine_vsync` takes): the GPU thread draws it while the host lays out its views. Finish it with
/// `lvl_map_host_frame_finish` on the same thread, in the same run loop pass. Returns false, starting nothing, where
/// the map can't present with its host (`lvl_map_can_present_with_host`) or a frame is already begun.
///
/// # Safety
/// `map` must be a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_host_frame_begin(map: *const LvlMap, frame_time_ns: u64) -> bool {
    guard(false, || {
        // SAFETY: guaranteed by the caller.
        let map = unsafe { &*map };
        #[cfg(target_vendor = "apple")]
        {
            let mut pending = map.host_frame.lock();
            if pending.is_some() || !map.map.can_present_with_host() {
                return false;
            }
            *pending = Some(map.map.host_frame(frame_time_ns));
            true
        }
        #[cfg(not(target_vendor = "apple"))]
        {
            let _ = (map, frame_time_ns);
            false
        }
    })
}

/// Waits for the frame `lvl_map_host_frame_begin` started and presents it with the calling thread's Core Animation
/// transaction, so it reaches the screen with the views that transaction moves. Returns bits: 1 the map's frame was
/// presented, 2 the map wants another frame (it's moving or loading: keep driving frames). 0 if none was begun.
///
/// # Safety
/// `map` must be a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_host_frame_finish(map: *const LvlMap) -> u32 {
    guard(0, || {
        // SAFETY: guaranteed by the caller.
        let map = unsafe { &*map };
        #[cfg(target_vendor = "apple")]
        {
            let Some(frame) = map.host_frame.lock().take() else { return 0 };
            let result = frame.wait();
            u32::from(result.presented) | (u32::from(result.wants_more) << 1)
        }
        #[cfg(not(target_vendor = "apple"))]
        {
            let _ = map;
            0
        }
    })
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

/// Shows labels in `language` (UTF-8 BCP 47 tag such as `de`, `pt-BR` or `zh-Hant`): labels using `localized_name()`
/// pick `name:<language>` (then its primary language), else English, else the Latin-script name, else the local name.
/// Null goes straight to English.
///
/// # Safety
/// `map` must be a live map; `language` null or a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lvl_map_set_language(map: *const LvlMap, language: *const c_char) {
    guard((), || {
        // SAFETY: guaranteed by the caller.
        let language = unsafe { string(language) };
        // SAFETY: guaranteed by the caller.
        unsafe { &*map }.map.set_language(language.as_deref());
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

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    /// Every camera, marker and location call (`capi/camera.rs`, `capi/markers.rs`, `capi/location.rs`), with what it
    /// does, without a GPU surface.
    #[test]
    fn camera_markers_and_location() {
        let host =
            LvlHost { ctx: null_mut(), fetch: None, cancel: None, wake: None, request_vsync: None, release: None };
        let config = LvlEngineConfig { cache_dir: null_mut(), cache_max_bytes: 0, backend: LvlBackend::Auto, host };
        // SAFETY: valid config; every handle below is live when used and freed once; outputs are writable.
        unsafe {
            let engine = lvl_engine_new(&config);
            let start = LvlCamera { lng: -122.68, lat: 45.52, zoom: 14.0, ..LvlCamera::default() };
            let map = lvl_map_new(engine, &start);
            // 200 × 150 points.
            lvl_map_surface_resize(map, 400, 300, 2.0);
            let mut camera = LvlCamera::default();
            let (mut x, mut y, mut lng, mut lat) = (0.0, 0.0, 0.0, 0.0);
            assert!(lvl_map_project(map, start.lng, start.lat, &mut x, &mut y));
            assert!(near(x, 100.0) && near(y, 75.0), "{x}, {y}");
            assert!(lvl_map_unproject(map, 100.0, 75.0, &mut lng, &mut lat));
            assert!(near(lng, start.lng) && near(lat, start.lat));
            assert!(!lvl_map_project(map, 0.0, 0.0, null_mut(), &mut y));
            assert!(!lvl_map_unproject(map, 0.0, 0.0, &mut lng, null_mut()));
            let mut bounds = [0.0; 4];
            assert!(lvl_map_visible_bounds(map, bounds.as_mut_ptr()));
            assert!(bounds[0] < start.lng && start.lng < bounds[2] && bounds[1] < start.lat && start.lat < bounds[3]);
            assert!(!lvl_map_visible_bounds(map, null_mut()));

            // Animations start from where the camera is (nothing moves before a frame); cancelled, it stays.
            let there = LvlCamera { zoom: 15.0, ..start };
            lvl_map_ease_to(map, &there, 300);
            lvl_map_fly_to(map, &there, 0);
            lvl_map_ease_to(map, std::ptr::null(), 0);
            lvl_map_fly_to(map, std::ptr::null(), 0);
            lvl_map_cancel_transitions(map);
            assert!(lvl_map_camera(map, &mut camera));
            assert_eq!(camera, start);

            // Fits apply at once with a jump, clear of the padding.
            let points = [-122.70, 45.50, -122.66, 45.54];
            let padding = LvlInsets { top: 10.0, right: 10.0, bottom: 40.0, left: 10.0 };
            assert!(lvl_map_fit_points(map, points.as_ptr(), 2, &padding, LvlTransition::Jump, 0));
            for p in points.chunks_exact(2) {
                assert!(lvl_map_project(map, p[0], p[1], &mut x, &mut y));
                assert!((10.0 - 1e-6..=190.0 + 1e-6).contains(&x) && (10.0 - 1e-6..=110.0 + 1e-6).contains(&y));
            }
            assert!(!lvl_map_fit_points(map, std::ptr::null(), 0, std::ptr::null(), LvlTransition::Ease, 0));
            lvl_map_fit_bounds(map, -122.70, 45.50, -122.66, 45.54, std::ptr::null(), LvlTransition::Jump, 0);
            assert!(lvl_map_camera(map, &mut camera));
            assert!((camera.lng + 122.68).abs() < 1e-9, "{camera:?}");
            lvl_map_set_padding(map, &padding);
            assert!(lvl_map_camera(map, &mut camera));
            assert_eq!((camera.padding_top, camera.padding_bottom), (10.0, 40.0));
            lvl_map_set_padding(map, std::ptr::null());
            assert!(lvl_map_camera(map, &mut camera));
            assert_eq!(camera.padding_bottom, 0.0);

            // Constraints: read back as set, and the camera moves inside them at once.
            let mut limits = LvlConstraints {
                min_zoom: 0.0,
                max_zoom: 0.0,
                min_pitch: 0.0,
                max_pitch: 0.0,
                has_bounds: true,
                west: 0.0,
                south: 0.0,
                east: 0.0,
                north: 0.0,
            };
            assert!(lvl_map_constraints(map, &mut limits));
            assert!(!limits.has_bounds && limits.max_zoom > 20.0);
            assert!(!lvl_map_constraints(map, null_mut()));
            assert!(lvl_map_camera(map, &mut camera));
            assert!(camera.zoom > 10.0, "{camera:?}");
            let set = LvlConstraints { min_zoom: 5.0, max_zoom: 10.0, ..limits };
            lvl_map_set_constraints(map, &set);
            lvl_map_set_constraints(map, std::ptr::null());
            assert!(lvl_map_constraints(map, &mut limits));
            assert_eq!(limits, set);
            assert!(lvl_map_camera(map, &mut camera));
            assert_eq!(camera.zoom, 10.0);

            // Gestures: every one but pitch at first.
            let all = LVL_GESTURE_PAN
                | LVL_GESTURE_ZOOM
                | LVL_GESTURE_ROTATE
                | LVL_GESTURE_DOUBLE_TAP_ZOOM
                | LVL_GESTURE_TWO_FINGER_TAP_ZOOM
                | LVL_GESTURE_QUICK_ZOOM;
            assert_eq!(lvl_map_gestures(map), all);
            lvl_map_set_gestures(map, LVL_GESTURE_PAN | LVL_GESTURE_PITCH);
            assert_eq!(lvl_map_gestures(map), LVL_GESTURE_PAN | LVL_GESTURE_PITCH);

            // Markers.
            assert!(lvl_map_camera(map, &mut camera));
            let pin = lvl_marker_icon(camera.lng, camera.lat, c"pin".as_ptr());
            assert_eq!((pin.kind, pin.anchor_x, pin.opacity, pin.visible), (LvlMarkerKind::Icon, 0.5, 1.0, true));
            assert!(pin.blocks_labels && pin.clickable && !pin.collides);
            let pin_id = lvl_map_add_marker(map, &pin);
            assert_ne!(pin_id, 0);
            assert_eq!(lvl_map_add_marker(map, &lvl_marker_icon(0.0, 0.0, std::ptr::null())), 0, "no icon");
            assert_eq!(lvl_map_add_marker(map, std::ptr::null()), 0);
            let mut view = LvlMarker { anchor_y: 1.0, ..lvl_marker_view(camera.lng, camera.lat, 40.0, 60.0) };
            let view_id = lvl_map_add_marker(map, &view);
            assert!(lvl_map_project(map, camera.lng, camera.lat, &mut x, &mut y));
            let mut places = [LvlMarkerPlace::default(); 2];
            assert_eq!(lvl_map_marker_layout(map, lvl_clock_now_ns(), places.as_mut_ptr(), places.len()), 1);
            let place = places[0];
            assert_eq!((place.id, place.rotation, place.opacity), (view_id, 0.0, 1.0));
            assert!(near(f64::from(place.x), x - 20.0) && near(f64::from(place.y), y - 60.0), "{place:?}");
            assert_eq!(lvl_map_marker_layout(map, lvl_clock_now_ns(), null_mut(), 0), 1);
            // Touches: the view (the pin's icon isn't registered, so it takes no room), and where in it.
            let mut ids = [0u64; 4];
            assert_eq!(lvl_map_markers_at(map, x, y - 30.0, ids.as_mut_ptr(), ids.len()), 1);
            assert_eq!(ids[0], view_id);
            assert_eq!(lvl_map_markers_at(map, x + 30.0, y - 30.0, ids.as_mut_ptr(), ids.len()), 0);
            assert_eq!(lvl_map_markers_at(map, x, y - 30.0, null_mut(), 0), 1);
            let mut local = [0f32; 2];
            assert!(lvl_map_marker_point(map, view_id, x + 5.0, y - 10.0, local.as_mut_ptr()));
            assert!(near(f64::from(local[0]), 25.0) && near(f64::from(local[1]), 50.0), "{local:?}");
            assert!(!lvl_map_marker_point(map, pin_id, x, y, local.as_mut_ptr()), "no icon");
            let mut now = LvlMarkerPlace::default();
            assert!(lvl_map_marker_place(map, view_id, &mut now));
            assert_eq!((now.width, now.height), (40.0, 60.0));
            assert!(near(f64::from(now.x), x - 20.0), "{now:?}");
            assert!(!lvl_map_marker_place(map, 999, &mut now));
            view.visible = false;
            assert!(lvl_map_update_marker(map, view_id, &view));
            assert!(!lvl_map_update_marker(map, 999, &view));
            assert!(!lvl_map_update_marker(map, view_id, std::ptr::null()));
            assert_eq!(lvl_map_marker_layout(map, lvl_clock_now_ns(), places.as_mut_ptr(), 1), 1);
            assert_eq!(places[0].opacity, 0.0, "hidden");
            assert!(lvl_map_remove_marker(map, pin_id));
            assert!(!lvl_map_remove_marker(map, pin_id));

            // The location puck: hidden at first; read back as set, without accuracy or heading as NaN.
            let mut here = lvl_location(0.0, 0.0);
            assert!(here.animated && here.accuracy.is_nan() && here.heading.is_nan());
            assert!(!lvl_map_location(map, &mut here));
            let fix = LvlLocation { accuracy: 20.0, heading: 90.0, ..lvl_location(camera.lng, camera.lat) };
            lvl_map_set_location(map, &fix);
            assert!(lvl_map_location(map, &mut here));
            assert_eq!(here, fix);
            assert!(!lvl_map_location(map, null_mut()));
            lvl_map_set_location(map, &LvlLocation { accuracy: -5.0, animated: false, ..fix });
            assert!(lvl_map_location(map, &mut here));
            assert!(here.accuracy.is_nan() && here.heading == 90.0 && !here.animated, "{here:?}");
            lvl_map_set_location(map, &lvl_location(f64::NAN, 0.0));
            assert!(!lvl_map_location(map, &mut here), "not finite: hidden");
            lvl_map_set_location(map, &fix);
            lvl_map_set_location(map, std::ptr::null());
            assert!(!lvl_map_location(map, &mut here));
            // Its look: Level's own, then the app's with an icon for the dot, then Level's again.
            let mut style = lvl_puck_style();
            assert_eq!((style.dot_radius, style.heading_spread), (6.0, 60.0));
            assert!(style.dot_icon.is_null() && style.heading_icon.is_null());
            style.dot_color = [1.0, 0.0, 0.0, 1.0];
            style.dot_icon = c"me".as_ptr();
            lvl_map_set_puck_style(map, &style);
            let set = (*map).map.puck_style();
            assert_eq!(set.dot_color, [1.0, 0.0, 0.0, 1.0]);
            assert_eq!((set.dot_icon.as_deref(), set.heading_icon), (Some("me"), None));
            lvl_map_set_puck_style(map, std::ptr::null());
            assert_eq!((*map).map.puck_style(), level::PuckStyle::default());

            lvl_map_free(map);
            lvl_engine_free(engine);
        }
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
            lvl_map_set_language(map, c"de".as_ptr());
            lvl_map_set_language(map, std::ptr::null());

            // Fonts: one added, then listed; bad data reports why.
            let font = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/fonts/NotoSans-Bold.ttf"));
            let font = font.expect("font file");
            let name = lvl_engine_add_font(engine, font.as_ptr(), font.len(), &mut error);
            assert!(error.is_null());
            assert_eq!(CStr::from_ptr(name).to_str().unwrap(), "Noto Sans Bold");
            lvl_string_free(name);
            assert!(lvl_engine_add_font(engine, b"nope".as_ptr(), 4, &mut error).is_null());
            assert!(!error.is_null());
            lvl_string_free(error);
            let fonts = lvl_engine_fonts(engine);
            let list = CStr::from_ptr(fonts).to_str().unwrap().to_owned();
            lvl_string_free(fonts);
            assert_eq!(list.lines().count(), 4, "{list}");

            // Icons: an image, SVG path data, an SVG document; replaced and removed.
            let pixels = [255u8; 2 * 2 * 4];
            let image =
                LvlIconImage { width: 2, height: 2, pixels: pixels.as_ptr(), premultiplied: false, pixel_ratio: 2.0 };
            assert!(lvl_engine_add_icon(engine, c"dot".as_ptr(), &image, false, &mut error));
            assert!(error.is_null());
            let wrong = LvlIconImage { width: 0, ..image };
            assert!(!lvl_engine_add_icon(engine, c"dot".as_ptr(), &wrong, false, &mut error));
            assert!(CStr::from_ptr(error).to_str().unwrap().contains("positive"));
            lvl_string_free(error);
            assert!(!lvl_engine_add_icon(engine, std::ptr::null(), &image, false, null_mut()));
            let path = LvlIconPath {
                data: c"M 0 0 H 24 V 24 Z".as_ptr(),
                fill: 0xff0000ff,
                filled: true,
                even_odd: false,
                stroke: 0x000000ff,
                stroke_width: 2.0,
                stroke_round: true,
            };
            let view_box = [0.0f32, 0.0, 24.0, 24.0];
            assert!(lvl_engine_add_vector_icon(
                engine,
                c"pin".as_ptr(),
                12.0,
                12.0,
                view_box.as_ptr(),
                &path,
                1,
                true,
                &mut error
            ));
            let broken = LvlIconPath { data: c"M 0 0 L x".as_ptr(), ..path };
            assert!(!lvl_engine_add_vector_icon(
                engine,
                c"pin".as_ptr(),
                12.0,
                12.0,
                view_box.as_ptr(),
                &broken,
                1,
                false,
                &mut error
            ));
            lvl_string_free(error);
            let svg =
                br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><rect width="4" height="4"/></svg>"#;
            let added =
                lvl_engine_add_svg_icon(engine, c"svg".as_ptr(), svg.as_ptr(), svg.len(), 0.0, 0.0, false, &mut error);
            assert_eq!(added, cfg!(feature = "svg"));
            if !added {
                assert!(CStr::from_ptr(error).to_str().unwrap().contains("SVG"));
                lvl_string_free(error);
            }
            assert!(lvl_engine_remove_icon(engine, c"dot".as_ptr()));
            assert!(!lvl_engine_remove_icon(engine, c"dot".as_ptr()));
            assert!(!lvl_engine_remove_icon(engine, std::ptr::null()));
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
            // Nothing loads without a fetcher: no features, as a JSON array.
            let land = [c"land".as_ptr()];
            for found in [
                lvl_map_query_point(map, 10.0, 12.0, 8.0, std::ptr::null(), 0),
                lvl_map_query_box(map, 40.0, 30.0, 0.0, 0.0, land.as_ptr(), 1),
            ] {
                assert_eq!(CStr::from_ptr(found).to_str().unwrap(), "[]");
                lvl_string_free(found);
            }
            let (source, id) = (c"openmaptiles".as_ptr(), c"7".as_ptr());
            assert!(lvl_map_set_feature_state(map, source, id, c"{\"hover\": true}".as_ptr(), std::ptr::null_mut()));
            assert!(lvl_map_remove_feature_state(map, source, id, c"hover".as_ptr(), std::ptr::null_mut()));
            for text in [lvl_map_feature_state(map, source, id), lvl_map_attributions(map)] {
                assert!(!text.is_null());
                lvl_string_free(text);
            }
            let mut image = LvlImage { width: 0, height: 0, rgba: null_mut(), len: 0, complete: true };
            // Without a fetcher nothing loads: the snapshot times out, showing the background.
            let snapped = lvl_map_snapshot(map, 200, &mut image);
            assert!(!lvl_map_snapshot(map, 0, null_mut()));
            lvl_map_surface_detach(map);
            lvl_engine_pause(engine);
            lvl_engine_resume(engine);
            lvl_engine_vsync(engine, 1);
            lvl_fetch_complete(engine, 99, 200, b"x".as_ptr(), 1); // unknown ids are ignored
            // The GPU comes up (or fails) in the background; either way exactly one such event arrives, among the
            // map's own (the gestures and the snapshot's frame moved its camera).
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let mut gpu = None;
            while std::time::Instant::now() < deadline {
                let event = lvl_engine_poll_event(engine);
                if event.is_null() {
                    if gpu.is_some() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    continue;
                }
                let text = CStr::from_ptr(event).to_str().unwrap().to_owned();
                lvl_string_free(event);
                let json: serde_json::Value = serde_json::from_str(&text).expect("events are JSON");
                match json["type"].as_str() {
                    Some("gpu_ready" | "failed") => {
                        assert!(gpu.is_none(), "one GPU event: {text}");
                        gpu = Some(json["type"].as_str().unwrap_or_default().to_owned());
                    }
                    Some(
                        "first_frame"
                        | "camera_changed"
                        | "camera_idle"
                        | "click"
                        | "long_press"
                        | "attributions_changed"
                        | "accessible_features",
                    ) => {
                        assert_eq!(json["map"].as_u64(), Some(lvl_map_id(map)), "{text}");
                    }
                    _ => panic!("unknown event {text}"),
                }
            }
            let gpu = gpu.expect("no GPU event");
            assert!(WOKEN.load(Ordering::SeqCst) >= 1);
            if gpu == "gpu_ready" {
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
