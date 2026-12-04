//! The [`Engine`] (one per process) and [`Map`] handles (one per map view).

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Sender, unbounded};
use parking_lot::Mutex;

use crate::cache::DiskCache;
use crate::control::{Control, SharedControl};
use crate::feature_state::StateJson;
use crate::fetch::Fetcher;
pub use crate::gpu_thread::HostFrameResult;
use crate::gpu_thread::geojson::GeoJson;
use crate::gpu_thread::{self, BuildStats, Msg};
use crate::loader::Loader;
use crate::location::{Location, PuckStyle};
use crate::markers::{Marker, MarkerId, MarkerPlace};
use crate::query::{QueryRegion, RenderedFeature};
use crate::resources::Resources;
use crate::style::MapStyle;
use crate::surface::SurfaceSource;
use crate::worker::WorkerPool;
use level_core::geojson::{FeatureId, feature_key};
use level_core::symbol::lock_atlas;
use level_geo::{
    Camera, CameraConstraints, CameraController, ChangeReason, DVec2, EaseOptions, EdgeInsets, FlyOptions,
    GestureConfig, LngLat, LngLatBounds, PlatformGesture, TouchEvent, Transition, Viewport,
};
use level_render::{GeometryAllocator, GpuOptions, Image};
use level_style::{Style, StyleChange, StyleError};
use level_text::{FontError, IconAtlas, IconError, IconImage, VectorIcon};

/// Identifies a map within its engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MapId(pub u64);

/// Asks the host for a vsync callback. On Android this is `AChoreographer`; on iOS a `CADisplayLink`.
pub trait VsyncRequester: Send + Sync + 'static {
    /// Requests one callback at the next vsync, delivered by calling [`Engine::vsync`]. Called only while the engine
    /// has something to draw, so an idle map costs no wakeups.
    fn request_vsync(&self);
}

/// Delivers vsync callbacks to an engine from any thread. See [`Engine::vsync_sink`].
#[derive(Clone)]
pub struct VsyncSink(Sender<Msg>);

impl fmt::Debug for VsyncSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VsyncSink")
    }
}

impl VsyncSink {
    /// Same as [`Engine::vsync`]. Returns `false` once the engine is gone.
    pub fn vsync(&self, frame_time_ns: u64) -> bool {
        self.0.send(Msg::Vsync(frame_time_ns)).is_ok()
    }
}

/// How frames are paced.
#[derive(Clone)]
pub enum FrameClock {
    /// The engine paces itself: while something is changing it renders frame after frame, and `Fifo` presentation
    /// blocks until the display is ready. Simple and fine for desktop.
    SelfPaced,
    /// The host's display link drives frames (mobile): the engine asks for vsync callbacks only when it needs them,
    /// and animations are timed from the vsync timestamps.
    External(Arc<dyn VsyncRequester>),
}

impl fmt::Debug for FrameClock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameClock::SelfPaced => f.write_str("SelfPaced"),
            FrameClock::External(_) => f.write_str("External"),
        }
    }
}

/// The default tile budget, [`EngineConfig::tile_cache_bytes`]. Low-RAM devices do with 24 MB (Android's SDK sets
/// that).
pub const DEFAULT_TILE_CACHE_BYTES: u64 = 64 * 1024 * 1024;

/// What the engine's caches hold now ([`Engine::memory`]), as of its last frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryUse {
    /// Built tiles across every map: their geometry, data and stateful features ([`EngineConfig::tile_cache_bytes`]
    /// bounds this, beyond the tiles in view).
    pub tiles: u64,
    /// The GPU buffers tile geometry lives in: the geometry, the free room in them and a few spare buffers.
    pub geometry_buffers: u64,
    /// The tiles' geometry in those buffers (counted in [`tiles`](Self::tiles) too). Tiles take
    /// `tiles - geometry + geometry_buffers` in all.
    pub geometry: u64,
}

/// Engine configuration.
pub struct EngineConfig {
    /// Where tiles are cached (the OS cache folder), and the driver's compiled pipelines unless
    /// [`GpuOptions::pipeline_cache_dir`] says otherwise. `None` disables the disk cache.
    pub cache_dir: Option<PathBuf>,
    /// Disk cache size cap in bytes.
    pub cache_max_bytes: u64,
    /// Memory for built tiles (their geometry on the GPU, their data and stateful features), across every map: tiles
    /// in view always stay, and others are kept, least recently used first, up to this. See
    /// [`Engine::set_tile_cache_bytes`].
    pub tile_cache_bytes: u64,
    /// GPU setup: backend, software adapter, MSAA.
    pub gpu: GpuOptions,
    /// Worker threads for tile work; 0 picks [`WorkerPool::default_threads`].
    pub worker_threads: usize,
    /// Fetches tiles and other resources.
    pub fetcher: Arc<dyn Fetcher>,
    /// How frames are paced: [`FrameClock::SelfPaced`] on desktop, the host's display link on mobile.
    pub frame_clock: FrameClock,
    /// Called (from any thread) when events are waiting in [`Engine::poll_events`]. Hosts use it to schedule a drain
    /// on their main thread. Called once per batch, not per event.
    pub waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl fmt::Debug for EngineConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineConfig")
            .field("cache_dir", &self.cache_dir)
            .field("cache_max_bytes", &self.cache_max_bytes)
            .field("tile_cache_bytes", &self.tile_cache_bytes)
            .field("gpu", &self.gpu)
            .field("worker_threads", &self.worker_threads)
            .field("frame_clock", &self.frame_clock)
            .finish_non_exhaustive()
    }
}

impl EngineConfig {
    /// A configuration with defaults: 250 MB disk cache (if `cache_dir` is set), 64 MB of built tiles, automatic
    /// backend, self-paced frames.
    pub fn new(fetcher: Arc<dyn Fetcher>) -> Self {
        Self {
            cache_dir: None,
            cache_max_bytes: 250 * 1024 * 1024,
            tile_cache_bytes: DEFAULT_TILE_CACHE_BYTES,
            gpu: GpuOptions::default(),
            worker_threads: 0,
            fetcher,
            frame_clock: FrameClock::SelfPaced,
            waker: None,
        }
    }
}

/// Something that happened that the host may care about. Drained with [`Engine::poll_events`].
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The GPU is ready, with the map's shaders compiled; `backend` is e.g. "Vulkan" and `adapter` the GPU name.
    GpuReady {
        /// The graphics API in use.
        backend: String,
        /// The GPU's name.
        adapter: String,
        /// Why Vulkan, asked for, didn't start (its driver is denied, failed or panicked), so OpenGL ES is in use.
        /// Hosts can remember it and ask for OpenGL ES next time.
        fallback: Option<String>,
    },
    /// The engine can't render (e.g. no usable GPU). Maps show nothing; the host should show a fallback.
    Failed {
        /// What went wrong.
        message: String,
    },
    /// A map presented its first complete frame (everything in view loaded and drawn): once after it gets a surface,
    /// and again after each new surface and each new style.
    FirstFrame(MapId),
    /// A map's camera moved. At most one per map per frame.
    CameraChanged {
        /// The map.
        map: MapId,
        /// Why, for the frame's last change: the user, an animation the app started, or an immediate app call.
        reason: ChangeReason,
    },
    /// A map's camera came to rest after moving: no touch down, no animation, no momentum. Once per rest.
    CameraIdle(MapId),
    /// A single tap on a map, confirmed once a double tap could no longer follow.
    Click(MapTap),
    /// A long press on a map.
    LongPress(MapTap),
    /// A tap on a [clickable](Marker::clickable) icon marker, as soon as the finger lifts. It isn't also a `Click`.
    MarkerClick {
        /// The map.
        map: MapId,
        /// The topmost clickable icon marker under the tap.
        marker: MarkerId,
    },
    /// A [host-paced](Map::set_host_paced) map needs a frame: drive one ([`Map::host_frame`]) with the next UI frame.
    /// Sent once until a host frame comes; while [`HostFrameResult::wants_more`] says so, keep driving frames.
    FrameWanted(MapId),
    /// A source's data is bad: GeoJSON that can't be read (the source keeps what it showed before, or shows
    /// nothing), features that were skipped, or [`Map::set_geojson`] for a source the style doesn't have.
    SourceError {
        /// The map.
        map: MapId,
        /// The source's id.
        source: String,
        /// What's wrong.
        message: String,
    },
    /// The attributions a map must show changed: a new style, a source added or removed, or a TileJSON that named
    /// its own. See [`Map::attributions`].
    AttributionsChanged {
        /// The map.
        map: MapId,
        /// The new list.
        attributions: Vec<String>,
    },
    /// What a map shows of the layers with an `accessibility` label changed, as of the map coming to rest (the camera
    /// still, labels placed, tiles arrived): for screen readers, which offer each feature where it is. Topmost layer
    /// first; at most [`MAX_ACCESSIBLE_FEATURES`](crate::MAX_ACCESSIBLE_FEATURES).
    AccessibleFeatures {
        /// The map.
        map: MapId,
        /// The features shown now.
        features: Vec<crate::AccessibleFeature>,
    },
}

/// Where on a map a tap or long press was.
#[derive(Clone, Debug, PartialEq)]
pub struct MapTap {
    /// The map.
    pub map: MapId,
    /// In logical px from the map's top-left.
    pub position: DVec2,
    /// The point on the map there, or `None` above the horizon.
    pub coordinate: Option<LngLat>,
    /// The features of the style's [interactive](level_style::Layer::interactive) layers there (within a finger's
    /// slop), topmost layer first.
    pub features: Vec<crate::query::RenderedFeature>,
}

/// A frame the host asked for with [`Map::host_frame`], being drawn.
#[cfg(all(target_os = "android", feature = "vulkan"))]
#[derive(Debug)]
pub struct HostFrame(crossbeam_channel::Receiver<HostFrameResult>);

#[cfg(all(target_os = "android", feature = "vulkan"))]
impl HostFrame {
    /// Waits until the frame is in the host's transaction (or wasn't needed), and says what happened.
    pub fn wait(self) -> HostFrameResult {
        self.0.recv().unwrap_or_default()
    }
}

/// A frame the host asked for with [`Map::host_frame`], being drawn.
#[cfg(all(target_vendor = "apple", feature = "metal"))]
#[derive(Debug)]
pub struct HostFrame(crossbeam_channel::Receiver<(HostFrameResult, Option<crate::apple::HostPresent>)>);

#[cfg(all(target_vendor = "apple", feature = "metal"))]
impl HostFrame {
    /// Waits until the frame is drawn (or wasn't needed) and presents it with the calling thread's Core Animation
    /// transaction: it reaches the screen when that commits, with whatever else the transaction changes. Says what
    /// happened.
    pub fn wait(self) -> HostFrameResult {
        let (result, present) = self.0.recv().unwrap_or_default();
        if let Some(present) = present {
            present.present();
        }
        result
    }
}

/// A picture of a map, from [`Map::snapshot`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// The pixels, at the map's physical size.
    pub image: Image,
    /// Everything in view had loaded. `false` if the timeout came first (offline, slow network): the picture shows
    /// what had arrived, with coarser tiles standing in for missing ones.
    pub complete: bool,
}

/// The tile builds workers have finished, from [`Engine::tile_builds`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TileBuilds {
    /// Whole tiles.
    pub tiles: u64,
    /// Patches: some style layers of a tile, rebuilt after a runtime edit.
    pub patches: u64,
    /// Style layers built, over both.
    pub layers: u64,
}

pub(crate) struct Shared {
    pub(crate) commands: Sender<Msg>,
    pub(crate) events: Mutex<VecDeque<Event>>,
    pub(crate) waker: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) wake_pending: AtomicBool,
    pub(crate) next_map: AtomicU64,
    pub(crate) workers: Arc<WorkerPool>,
    pub(crate) cache: Option<Arc<DiskCache>>,
    pub(crate) loader: Loader,
    pub(crate) resources: Resources,
    /// What workers built.
    pub(crate) builds: Arc<BuildStats>,
    /// [`EngineConfig::tile_cache_bytes`], as set now.
    pub(crate) tile_cache_bytes: AtomicU64,
    /// [`Engine::set_online`]: whether the host has a network.
    pub(crate) online: AtomicBool,
    /// [`MemoryUse`], as of the GPU thread's last frame.
    pub(crate) tile_bytes: AtomicU64,
    pub(crate) geometry_bytes: AtomicU64,
    pub(crate) geometry_used: AtomicU64,
    /// Whether icon surfaces work: 0 until the GPU is ready, then 1 (yes) or 2 (no).
    #[cfg(all(target_os = "android", feature = "vulkan"))]
    pub(crate) icon_surfaces: std::sync::atomic::AtomicU8,
}

impl Shared {
    pub(crate) fn send(&self, msg: Msg) {
        // The GPU thread only exits when the engine is dropped, so a failed send just means we're shutting down.
        let _ = self.commands.send(msg);
    }

    /// See [`Engine::icon_surfaces_supported`].
    #[cfg(all(target_os = "android", feature = "vulkan"))]
    pub(crate) fn icon_surfaces_supported(&self) -> Option<bool> {
        match self.icon_surfaces.load(Ordering::Acquire) {
            0 => None,
            state => Some(state == 1),
        }
    }

    pub(crate) fn push_event(&self, event: Event) {
        self.events.lock().push_back(event);
        if !self.wake_pending.swap(true, Ordering::AcqRel)
            && let Some(waker) = &self.waker
        {
            waker();
        }
    }
}

/// The map engine. Create one per process; it owns the GPU, worker threads and caches, and every map shares them.
pub struct Engine {
    shared: Arc<Shared>,
    gpu_thread: Option<JoinHandle<()>>,
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine").finish_non_exhaustive()
    }
}

impl Engine {
    /// Starts the engine: spawns the GPU thread (which initialises the GPU in the background) and the workers.
    /// Returns immediately; [`Event::GpuReady`] or [`Event::Failed`] follows.
    pub fn new(config: EngineConfig) -> Self {
        let (commands, inbox) = unbounded();
        let cache = config.cache_dir.as_ref().and_then(|dir| match DiskCache::open(dir, config.cache_max_bytes) {
            Ok(cache) => Some(Arc::new(cache)),
            Err(e) => {
                log::warn!("tile cache disabled: can't open {}: {e}", dir.display());
                None
            }
        });
        let threads = if config.worker_threads == 0 { WorkerPool::default_threads() } else { config.worker_threads };
        let workers = Arc::new(WorkerPool::new(threads));
        let loader = Loader::new(workers.clone(), cache.clone(), config.fetcher);
        let shared = Arc::new(Shared {
            commands,
            events: Mutex::new(VecDeque::new()),
            waker: config.waker,
            wake_pending: AtomicBool::new(false),
            next_map: AtomicU64::new(1),
            workers,
            cache,
            loader,
            resources: Resources::new(),
            builds: Arc::default(),
            tile_cache_bytes: AtomicU64::new(config.tile_cache_bytes),
            online: AtomicBool::new(true),
            tile_bytes: AtomicU64::new(0),
            geometry_bytes: AtomicU64::new(0),
            geometry_used: AtomicU64::new(0),
            #[cfg(all(target_os = "android", feature = "vulkan"))]
            icon_surfaces: std::sync::atomic::AtomicU8::new(0),
        });
        // Worker jobs don't hold `Shared`, so the engine's state is freed on the thread that drops the engine.
        if let Some(cache) = shared.cache.clone() {
            shared.workers.submit(i64::MIN, move || {
                if let Err(e) = cache.scan() {
                    log::warn!("tile cache scan failed: {e}");
                }
            });
        }
        let allocator = GeometryAllocator::new();
        let mut gpu = config.gpu;
        // Beside the tiles, which the tile cache leaves be: the Vulkan canary, and the driver's compiled pipelines.
        let canary = gpu_thread::Canary::new(config.cache_dir.as_deref());
        if gpu.pipeline_cache_dir.is_none() {
            gpu.pipeline_cache_dir = config.cache_dir;
        }
        let gpu_thread = gpu_thread::spawn(shared.clone(), inbox, gpu, config.frame_clock, allocator, canary);
        Self { shared, gpu_thread: Some(gpu_thread) }
    }

    /// Creates a map showing `camera`. It draws nothing until a surface is attached, and only its background until
    /// a style is set.
    pub fn create_map(&self, camera: Camera) -> Map {
        let id = MapId(self.shared.next_map.fetch_add(1, Ordering::Relaxed));
        let control = Control::shared(CameraController::new(camera.sanitized(), Viewport::default()));
        self.shared.send(Msg::CreateMap { map: id, control: control.clone() });
        Map { id, shared: self.shared.clone(), control, style: Mutex::new(None), feature_states: Mutex::default() }
    }

    /// A cheap, thread-safe handle for delivering vsync callbacks, for display-link threads created before the engine.
    pub fn vsync_sink(&self) -> VsyncSink {
        VsyncSink(self.shared.commands.clone())
    }

    /// Delivers a vsync callback requested through [`FrameClock::External`]. `frame_time_ns` is the display's
    /// timestamp for the frame being produced (Choreographer's frame time, CADisplayLink's target timestamp).
    pub fn vsync(&self, frame_time_ns: u64) {
        self.shared.send(Msg::Vsync(frame_time_ns));
    }

    /// Stops all GPU work until [`resume`](Self::resume); returns once in-flight GPU work has finished.
    /// iOS requires this before the app enters the background.
    pub fn pause(&self) {
        let (done, wait) = crossbeam_channel::bounded(1);
        self.shared.send(Msg::Pause(done));
        let _ = wait.recv();
    }

    /// Resumes after [`pause`](Self::pause).
    pub fn resume(&self) {
        self.shared.send(Msg::Resume);
    }

    /// Frees what can be had again: every built tile no map's view needs, and the GPU buffers left empty. Maps keep
    /// what they show, so nothing goes blank; panning loads tiles afresh (from the disk cache). Call it when the OS
    /// warns of memory pressure: Android's `onTrimMemory`, iOS's memory warning.
    pub fn trim(&self) {
        self.shared.send(Msg::Trim);
    }

    /// Whether the device has a network, as the host knows it (online until told otherwise). Offline, the engine
    /// doesn't wake up to retry what failed to load: maps show what the caches hold, and try what's in view again
    /// whenever they draw anyway. Back online, everything that failed is tried again at once, rather than when its
    /// backoff runs out (up to a minute later). Android's SDK reports it from `ConnectivityManager`.
    pub fn set_online(&self, online: bool) {
        if self.shared.online.swap(online, Ordering::Relaxed) != online {
            self.shared.send(Msg::Online(online));
        }
    }

    /// Sets [`EngineConfig::tile_cache_bytes`]. Lowering it frees tiles beyond it at the next frame.
    pub fn set_tile_cache_bytes(&self, bytes: u64) {
        self.shared.tile_cache_bytes.store(bytes, Ordering::Relaxed);
    }

    /// What the engine's caches hold, as of its last frame.
    pub fn memory(&self) -> MemoryUse {
        MemoryUse {
            tiles: self.shared.tile_bytes.load(Ordering::Relaxed),
            geometry_buffers: self.shared.geometry_bytes.load(Ordering::Relaxed),
            geometry: self.shared.geometry_used.load(Ordering::Relaxed),
        }
    }

    /// Takes the events that happened since the last call.
    pub fn poll_events(&self) -> Vec<Event> {
        self.shared.wake_pending.store(false, Ordering::Release);
        self.shared.events.lock().drain(..).collect()
    }

    /// Takes the oldest pending event, if any. Hosts that drain one at a time (the C API) call it until `None`.
    pub fn poll_event(&self) -> Option<Event> {
        let mut events = self.shared.events.lock();
        let event = events.pop_front();
        if events.is_empty() {
            // Cleared under the lock, so an event pushed after this point wakes the host again.
            self.shared.wake_pending.store(false, Ordering::Release);
        }
        event
    }

    /// The on-disk tile cache, if enabled.
    pub fn disk_cache(&self) -> Option<&DiskCache> {
        self.shared.cache.as_deref()
    }

    /// The tile builds workers have finished since the engine started, over every map. For tests and diagnostics.
    pub fn tile_builds(&self) -> TileBuilds {
        let builds = &self.shared.builds;
        TileBuilds {
            tiles: builds.tiles.load(Ordering::Relaxed),
            patches: builds.patches.load(Ordering::Relaxed),
            layers: builds.layers.load(Ordering::Relaxed),
        }
    }

    /// Adds a font file (TrueType or OpenType; the first face of a collection) for every map, and returns its full
    /// name ("Family Style"), which styles name in their `fonts` stacks. A font with the name of one already added
    /// (the built-in Noto Sans included) replaces it. Labels already shown are laid out again with it.
    ///
    /// # Errors
    ///
    /// When the data isn't a font Level can use.
    pub fn add_font(&self, data: impl Into<Arc<[u8]>>) -> Result<String, FontError> {
        let name = self.shared.resources.add_font(data.into())?;
        self.shared.send(Msg::ResourcesChanged);
        Ok(name)
    }

    /// The full names of the fonts styles can use: the built-in Noto Sans Regular, Medium and Bold, then the fonts
    /// added.
    pub fn fonts(&self) -> Vec<String> {
        self.shared.resources.font_names()
    }

    /// Registers an image as the icon `name` (replacing any icon of that name), for every map. A style shows it with
    /// `"icon": "'name'"`. An SDF icon keeps only the image's shape (its alpha), which the style tints with
    /// `icon_color`.
    ///
    /// # Errors
    ///
    /// When the pixels don't match the size, the size or pixel ratio is not positive, or the image is too large
    /// (2046 px a side) or the icon pages are full.
    pub fn add_icon(&self, name: &str, image: &IconImage<'_>, sdf: bool) -> Result<(), IconError> {
        self.shared.resources.add_icon(name, image, sdf)?;
        self.shared.send(Msg::ResourcesChanged);
        Ok(())
    }

    /// Registers SVG path data as the icon `name` (replacing any icon of that name), for every map. It is drawn at
    /// the scale of the densest screen a map has shown on, and drawn again if a map shows on a denser one.
    ///
    /// # Errors
    ///
    /// When the size or view box is not positive, the path data doesn't parse, or the icon is too large.
    pub fn add_vector_icon(&self, name: &str, icon: VectorIcon, sdf: bool) -> Result<(), IconError> {
        self.shared.resources.add_vector_icon(name, icon, sdf)?;
        self.shared.send(Msg::ResourcesChanged);
        Ok(())
    }

    /// Registers an SVG document as the icon `name` (replacing any icon of that name), for every map: anything SVG
    /// draws (gradients, groups, opacity, clipping, masks, filters) except text, which should be converted to paths,
    /// and embedded raster images. Its size is `size_dp`, or the document's width and height. Drawn at the scale of
    /// the densest screen a map has shown on, and again if a map shows on a denser one.
    ///
    /// # Errors
    ///
    /// When the document can't be read, the size is not positive, or the icon is too large.
    #[cfg(feature = "svg")]
    pub fn add_svg_icon(&self, name: &str, svg: &[u8], size_dp: Option<[f32; 2]>, sdf: bool) -> Result<(), IconError> {
        self.shared.resources.add_svg_icon(name, svg.into(), size_dp, sdf)?;
        self.shared.send(Msg::ResourcesChanged);
        Ok(())
    }

    /// Removes the icon `name`. Returns whether there was one.
    pub fn remove_icon(&self, name: &str) -> bool {
        let removed = self.shared.resources.remove_icon(name);
        if removed {
            self.shared.send(Msg::ResourcesChanged);
        }
        removed
    }

    /// The largest side an icon can have, in texels (pixels of its image).
    pub fn max_icon_side(&self) -> u32 {
        self.shared.resources.max_icon_side()
    }

    /// Whether [icon surfaces](Self::create_icon_surface) work on this device: `None` until the GPU is ready
    /// ([`Event::GpuReady`]), then whether it can take frames drawn by other APIs (Vulkan with Android's hardware
    /// buffer interop; not the OpenGL ES fallback).
    #[cfg(all(target_os = "android", feature = "vulkan"))]
    pub fn icon_surfaces_supported(&self) -> Option<bool> {
        self.shared.icon_surfaces_supported()
    }

    /// A window, `width` × `height` px, whose every frame becomes the icon `name` at `pixel_ratio` px per dp
    /// (replacing any icon of that name), for every map: the app draws a view into it on the GPU (a composable,
    /// through a `HardwareRenderer`), and markers showing the icon show the view, drawn by the engine in the map's own
    /// frames. See [`IconSurface`](crate::IconSurface).
    ///
    /// # Errors
    ///
    /// When icon surfaces aren't [supported](Self::icon_surfaces_supported) (or the GPU isn't ready yet), the size is
    /// empty or larger than [an icon can be](Self::max_icon_side), or the pixel ratio isn't positive.
    #[cfg(all(target_os = "android", feature = "vulkan"))]
    pub fn create_icon_surface(
        &self,
        name: &str,
        width: u32,
        height: u32,
        pixel_ratio: f32,
    ) -> Result<crate::IconSurface, crate::IconSurfaceError> {
        crate::IconSurface::new(&self.shared, name, width, height, pixel_ratio)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.send(Msg::Shutdown);
        if let Some(thread) = self.gpu_thread.take() {
            let _ = thread.join();
        }
    }
}

/// One map view. Cheap; create one per map on screen. Dropping it releases its surface and GPU resources.
pub struct Map {
    id: MapId,
    shared: Arc<Shared>,
    /// The camera and gestures, shared with the GPU thread.
    control: SharedControl,
    /// The style as the calls so far left it: runtime edits are checked against it (the GPU thread has its own copy).
    /// Locked while an edit is sent, so the GPU thread gets them in the order they were made.
    style: Mutex<Option<Arc<Style>>>,
    /// Feature state as the calls so far left it, by source id and feature key (the GPU thread has its own copy).
    /// Locked while a change is sent, so the GPU thread gets them in order.
    feature_states: Mutex<HashMap<String, HashMap<u64, StateJson>>>,
}

impl fmt::Debug for Map {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Map").field("id", &self.id).finish()
    }
}

impl Map {
    /// This map's id (events refer to it).
    pub fn id(&self) -> MapId {
        self.id
    }

    /// Replaces what the map draws, runtime edits included. Tiles of the old style stop loading at once.
    pub fn set_style(&self, style: MapStyle) {
        let mut copy = self.style.lock();
        *copy = Some(style.shared_document().clone());
        // Feature state belongs to the old style's sources.
        self.feature_states.lock().clear();
        self.shared.send(Msg::SetStyle { map: self.id, style: Box::new(style) });
    }

    /// Adds a layer from JSONC, below the layer `before`, or on top when `before` is `None` (`docs/STYLE.md` §13). The
    /// tiles in view build it alone, and the rest of each tile stays as it is.
    ///
    /// Every edit is checked at once, exactly as the same content in a style document, against the style as the calls
    /// so far left it; a map without a style starts from an empty one. The map then applies it on its own thread,
    /// redoing as little as the returned [`StyleChange`] says. [`set_style`](Self::set_style) drops every edit.
    ///
    /// # Errors
    ///
    /// When `before` isn't a layer (`unknown-layer`), the id is taken (`duplicate-layer-id`), or the layer is invalid.
    /// Positions in the error point into `json`. The style is unchanged.
    pub fn add_layer_json(&self, json: &str, before: Option<&str>) -> Result<StyleChange, StyleError> {
        self.edit_style(|style| style.add_layer_json(json, before))
    }

    /// Removes the layer `id`. Its buckets are dropped; nothing is rebuilt.
    ///
    /// # Errors
    ///
    /// When there's no such layer (`unknown-layer`, with a suggestion).
    pub fn remove_layer(&self, id: &str) -> Result<StyleChange, StyleError> {
        self.edit_style(|style| style.remove_layer(id))
    }

    /// Sets a property (or common field) of layer `layer` from a JSON value; `null` resets it to its default. `name` is
    /// any layer key except `id`, `type` and `source`; nested keys use dots (`text_background.radius`). A paint value
    /// blends from the old one over the layer's transition, with no tile work; other changes rebuild the layer alone
    /// in the tiles in view, which draw the old version until then.
    ///
    /// # Errors
    ///
    /// When the layer doesn't exist, `name` isn't a key of this layer type (`unknown-key`, an error here), or the
    /// value is invalid for it. Positions in the error point into the JSON text of `value`. The style is unchanged.
    pub fn set_layer_property(
        &self,
        layer: &str,
        name: &str,
        value: serde_json::Value,
    ) -> Result<StyleChange, StyleError> {
        self.edit_style(|style| style.set_layer_property(layer, name, value))
    }

    /// Sets the filter of layer `layer` from expression text; an empty string removes it. The layer is rebuilt alone in
    /// the tiles in view.
    ///
    /// # Errors
    ///
    /// When the layer doesn't exist or is a background layer, or the filter doesn't compile to a Bool that depends
    /// only on zoom and feature data. Positions in the error point into `filter`. The style is unchanged.
    pub fn set_filter(&self, layer: &str, filter: &str) -> Result<StyleChange, StyleError> {
        self.edit_style(|style| style.set_filter(layer, filter))
    }

    /// Adds a source from JSONC (a vector source from a TileJSON URL or URL templates, or GeoJSON). It loads nothing
    /// until a layer draws it.
    ///
    /// # Errors
    ///
    /// When `id` is empty or taken, or the source is invalid (positions point into `json`). The style is unchanged.
    pub fn add_source_json(&self, id: &str, json: &str) -> Result<StyleChange, StyleError> {
        self.edit_style(|style| style.add_source_json(id, json))
    }

    /// Removes the source `id`, and its tiles.
    ///
    /// # Errors
    ///
    /// When there's no such source, or layers still draw it (the error names them). The style is unchanged.
    pub fn remove_source(&self, id: &str) -> Result<StyleChange, StyleError> {
        let change = self.edit_style(|style| style.remove_source(id))?;
        self.feature_states.lock().remove(id);
        Ok(change)
    }

    /// Sets feature state (`docs/STYLE.md` §12): merges `state` into the state of feature `id` of source `source`. A
    /// `null` value removes its key. Paint that reads `state.key` shows the change at once, fading over the layer's
    /// transition, without rebuilding tiles. Vector tile features are known by their numeric id, GeoJSON features by
    /// their `id` (or `promote_id` property).
    ///
    /// State is kept until it's removed, the source is removed or the style is replaced, and it applies to tiles that
    /// load later too. It can be set before the source has loaded, or for features not on screen.
    pub fn set_feature_state(&self, source: &str, id: &FeatureId, state: &StateJson) {
        self.change_feature_state(source, id, |current| {
            for (key, value) in state {
                if value.is_null() {
                    current.remove(key);
                } else {
                    current.insert(key.clone(), value.clone());
                }
            }
        });
    }

    /// Removes key `key` of the state of feature `id` of source `source`, or all of its state when `key` is `None`.
    pub fn remove_feature_state(&self, source: &str, id: &FeatureId, key: Option<&str>) {
        self.change_feature_state(source, id, |current| match key {
            Some(key) => {
                current.remove(key);
            }
            None => current.clear(),
        });
    }

    /// The state of feature `id` of source `source`, as set so far (empty when it has none).
    pub fn feature_state(&self, source: &str, id: &FeatureId) -> StateJson {
        let states = self.feature_states.lock();
        states.get(source).and_then(|features| features.get(&feature_key(id))).cloned().unwrap_or_default()
    }

    /// Changes the state of feature `id` of `source` with `change`, and sends it to the GPU thread if it changed.
    fn change_feature_state(&self, source: &str, id: &FeatureId, change: impl FnOnce(&mut StateJson)) {
        let key = feature_key(id);
        let mut states = self.feature_states.lock();
        let features = states.entry(source.to_owned()).or_default();
        let mut state = features.get(&key).cloned().unwrap_or_default();
        change(&mut state);
        if features.get(&key).map_or(state.is_empty(), |old| *old == state) {
            return;
        }
        if state.is_empty() {
            features.remove(&key);
        } else {
            features.insert(key, state.clone());
        }
        self.shared.send(Msg::SetFeatureState { map: self.id, source: source.to_owned(), key, state });
    }

    /// Makes `edit` to the map's copy of its style and, if it's valid, has the GPU thread show the result.
    fn edit_style(
        &self,
        edit: impl FnOnce(&mut Style) -> Result<StyleChange, StyleError>,
    ) -> Result<StyleChange, StyleError> {
        let mut copy = self.style.lock();
        let mut document = match &*copy {
            Some(document) => Style::clone(document),
            None => Style::from_jsonc(r#"{ "version": 1, "layers": [] }"#)?,
        };
        let change = edit(&mut document)?;
        if change == StyleChange::None {
            return Ok(change);
        }
        let document = Arc::new(document);
        *copy = Some(document.clone());
        self.shared.send(Msg::EditStyle { map: self.id, document, change: change.clone() });
        Ok(change)
    }

    /// Shows the style in another theme (`None`: its base palette; unknown names show the base palette too). When
    /// `animated`, every colour cross-fades over the style's `transition`. Tiles aren't rebuilt, except those whose
    /// per-feature colours compute with palette tokens (`docs/STYLE.md` §6).
    pub fn set_theme(&self, theme: Option<&str>, animated: bool) {
        self.shared.send(Msg::SetTheme { map: self.id, theme: theme.map(str::to_owned), animated });
    }

    /// Shows labels in `language`, a BCP 47 tag such as `"de"`, `"pt-BR"` or `"zh-Hant"`: labels that use
    /// `localized_name()` pick `name:<language>` (then its primary language, `name:pt`), else English, else the
    /// Latin-script name, else the local name. `None` (the default) goes straight to English.
    pub fn set_language(&self, language: Option<&str>) {
        let language = language.map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned);
        self.shared.send(Msg::SetLanguage { map: self.id, language });
    }

    /// Replaces the data of the style's GeoJSON source `source` (until the next [`set_style`](Self::set_style)).
    /// Returns at once: the data is fetched (for a URL) and indexed on a worker, and the map keeps showing the old
    /// data until the new data's tiles are ready. Bad data, or a source the style doesn't have, is reported as
    /// [`Event::SourceError`].
    pub fn set_geojson(&self, source: &str, data: impl Into<GeoJson>) {
        self.shared.send(Msg::SetGeoJson { map: self.id, source: source.to_owned(), data: data.into() });
    }

    /// Runs `f` on the camera controller, then has the map drawn.
    fn control<R>(&self, f: impl FnOnce(&mut CameraController) -> R) -> R {
        let result = f(self.control.lock().controller());
        self.shared.send(Msg::Wake { map: self.id });
        result
    }

    /// The camera now: every touch and camera call so far is in it, and animations as of the last frame.
    pub fn camera(&self) -> Camera {
        *self.control.lock().transform().camera()
    }

    /// Moves the camera at once, stopping any animation or momentum. It's constrained (zoom, pitch, bounds).
    pub fn jump_to(&self, camera: Camera) {
        self.control(|c| c.jump_to(camera));
    }

    /// Eases to `camera`: duration and easing curve from `options` (the platform's default ease otherwise). With
    /// [`around`](EaseOptions::around), the ground point under that screen point stays put and the target's centre is
    /// ignored. Stops other animations and momentum; a touch stops it.
    pub fn ease_to(&self, camera: Camera, options: EaseOptions) {
        self.control(|c| c.ease_to(camera, options));
    }

    /// Flies to `camera`, zooming out and back in along the way for long distances (van Wijk–Nuij). The duration
    /// follows the distance unless `options` sets it. Stops other animations and momentum; a touch stops it.
    pub fn fly_to(&self, camera: Camera, options: FlyOptions) {
        self.control(|c| c.fly_to(camera, options));
    }

    /// Moves so that `bounds` fits the view inside the camera's padding plus `padding`, keeping the bearing, without
    /// pitch, at most at the maximum zoom.
    pub fn fit_bounds(&self, bounds: &LngLatBounds, padding: EdgeInsets, transition: Transition) {
        self.control(|c| c.fit(bounds, padding, transition));
    }

    /// Like [`fit_bounds`](Self::fit_bounds) around `points`. Returns `false`, and does nothing, if none is finite.
    pub fn fit_points(&self, points: &[LngLat], padding: EdgeInsets, transition: Transition) -> bool {
        self.control(|c| c.fit_points(points, padding, transition))
    }

    /// Sets the padding: the parts of the map covered by the app's UI (a sheet, a toolbar). The camera's centre is
    /// the centre of the rest of the view, and fits keep clear of it. The camera stays where it is, so the map shifts
    /// by the change. Stops animations and momentum.
    pub fn set_padding(&self, padding: EdgeInsets) {
        self.control(|c| {
            let camera = Camera { padding, ..*c.camera() };
            c.jump_to(camera);
        });
    }

    /// Stops any animation, momentum or spring where it is.
    pub fn cancel_transitions(&self) {
        self.control(CameraController::cancel_transitions);
    }

    /// Limits the camera (zoom range, pitch, the area the centre stays in). The camera moves inside them at once.
    pub fn set_constraints(&self, constraints: CameraConstraints) {
        self.control(|c| c.set_constraints(constraints));
    }

    /// The camera's limits.
    pub fn constraints(&self) -> CameraConstraints {
        *self.control.lock().controller().constraints()
    }

    /// Sets which gestures move the map and how they feel (thresholds, fling physics, zoom limits).
    pub fn set_gestures(&self, config: GestureConfig) {
        self.control(|c| c.set_gesture_config(config));
    }

    /// Which gestures move the map and how they feel.
    pub fn gestures(&self) -> GestureConfig {
        *self.control.lock().controller().gesture_config()
    }

    /// Where `point` is on screen now, in logical px from the map's top-left, or `None` if it's behind the camera.
    pub fn project(&self, point: LngLat) -> Option<DVec2> {
        self.control.lock().transform().project_checked(point)
    }

    /// The point on the map at `position` (logical px from the map's top-left), or `None` above the horizon.
    pub fn unproject(&self, position: DVec2) -> Option<LngLat> {
        self.control.lock().transform().unproject(position)
    }

    /// The smallest bounds holding everything in view now.
    pub fn visible_bounds(&self) -> LngLatBounds {
        self.control.lock().transform().visible_bounds()
    }

    /// Adds a marker (see [`Marker`]) and returns its id.
    pub fn add_marker(&self, marker: Marker) -> MarkerId {
        let id = self.control.lock().markers.add(marker);
        self.shared.send(Msg::Wake { map: self.id });
        id
    }

    /// Replaces marker `id` (to move it, restyle it, show or hide it). Returns `false` if there's no such marker.
    pub fn update_marker(&self, id: MarkerId, marker: Marker) -> bool {
        let updated = self.control.lock().markers.update(id, marker);
        self.shared.send(Msg::Wake { map: self.id });
        updated
    }

    /// Removes marker `id`. Returns `false` if there was no such marker.
    pub fn remove_marker(&self, id: MarkerId) -> bool {
        let removed = self.control.lock().markers.remove(id);
        self.shared.send(Msg::Wake { map: self.id });
        removed
    }

    /// Marker `id`, as last set.
    pub fn marker(&self, id: MarkerId) -> Option<Marker> {
        self.control.lock().markers.get(id).cloned()
    }

    /// Where the view markers are in the frame shown at `frame_time_ns` (the display's timestamp for the frame, on
    /// [`clock::now_ns`](crate::clock::now_ns)'s clock: Choreographer's or `CADisplayLink`'s): the camera is advanced
    /// to that time, exactly as the map will draw that frame. Hosts call it as they lay out each frame, and move their
    /// views to `out` (which is cleared first). Every view marker is in `out`, bottom first.
    pub fn marker_layout(&self, frame_time_ns: u64, out: &mut Vec<MarkerPlace>) {
        let mut control = self.control.lock();
        control.tick(frame_time_ns);
        control.markers.layout(control.transform(), out);
    }

    /// The markers shown at `position` (logical px from the map's top-left) now, topmost first: where a touch there
    /// lands. View markers come above icon markers (hosts draw views over the map), each by `z_index`, then newest.
    /// Hidden markers, markers faded out by collisions and icon markers whose icon isn't registered aren't there.
    pub fn markers_at(&self, position: DVec2) -> Vec<MarkerId> {
        self.with_markers(|markers, transform, icons| markers.at(position, transform, icons))
    }

    /// `position` (logical px on the map) in marker `id`'s content now: logical px from the content's top-left, in
    /// its own unrotated frame, as a touch lands in an app view the marker shows. `None` if the marker isn't shown.
    pub fn marker_point(&self, id: MarkerId, position: DVec2) -> Option<DVec2> {
        self.with_markers(|markers, transform, icons| markers.local_point(id, position, transform, icons))
    }

    /// Where marker `id` is now, if it's shown (see [`markers_at`](Self::markers_at)).
    pub fn marker_place(&self, id: MarkerId) -> Option<MarkerPlace> {
        self.with_markers(|markers, transform, icons| markers.place(id, transform, icons))
    }

    /// The features the map draws in `region` now, of `layers` (their ids; `None`: every layer), topmost layer first
    /// (see [`crate::query`]). Asks the GPU thread, so it **blocks** until the thread gets to it: at most about a frame.
    /// Markers aren't features: see [`markers_at`](Self::markers_at).
    pub fn query_rendered_features(&self, region: QueryRegion, layers: Option<&[&str]>) -> Vec<RenderedFeature> {
        let (done, wait) = crossbeam_channel::bounded(1);
        let layers = layers.map(|ids| ids.iter().map(|id| (*id).to_owned()).collect());
        self.shared.send(Msg::Query { map: self.id, region, layers, done });
        wait.recv().unwrap_or_default()
    }

    /// Shows the location puck at `location` (see [`Location`]), or hides it (`None`). An
    /// [animated](Location::animated) location glides there over 500 ms from where the puck is shown; the first one,
    /// and one that isn't animated, show at once. The puck is drawn in the map's own frames, above every label and
    /// below the markers, and labels keep clear of its dot. It isn't drawn until the map has a style.
    pub fn set_location(&self, location: Option<Location>) {
        self.control.lock().puck.set(location, crate::clock::now_ns());
        self.shared.send(Msg::Wake { map: self.id });
    }

    /// The location as last set (not where the puck is during a glide).
    pub fn location(&self) -> Option<Location> {
        self.control.lock().puck.location()
    }

    /// The attributions of the sources the map draws, in style order, each once: a source's `attribution` in the
    /// style, or else its TileJSON's. They may hold HTML links (`<a href="…">`). Data such as OpenStreetMap's must
    /// be credited where the map is shown: show these (the SDKs' ⓘ button does). Up to date as of the map's last
    /// frame; [`Event::AttributionsChanged`] tells of changes.
    pub fn attributions(&self) -> Vec<String> {
        self.control.lock().attributions.clone()
    }

    /// Sets how the location puck looks: its colours and sizes, and the app's icons in place of Level's dot and
    /// heading cone.
    pub fn set_puck_style(&self, style: PuckStyle) {
        self.control.lock().puck.set_style(style);
        self.shared.send(Msg::Wake { map: self.id });
    }

    /// How the location puck looks.
    pub fn puck_style(&self) -> PuckStyle {
        self.control.lock().puck.style().clone()
    }

    /// Runs `f` with the markers, the camera now and the icons. The icon atlas is locked before `control`, never
    /// after: the GPU thread and workers never lock `control` while they hold the atlas.
    fn with_markers<R>(&self, f: impl FnOnce(&crate::markers::Markers, &level_geo::Transform, &IconAtlas) -> R) -> R {
        let symbols = self.shared.resources.symbols();
        let icons = lock_atlas(&symbols.icons);
        let control = self.control.lock();
        f(&control.markers, control.transform(), &icons)
    }

    /// Feeds a raw touch event (Android, desktop) to the map's gesture recogniser. Positions are logical px from the
    /// map's top-left; times are nanoseconds on [`clock::now_ns`](crate::clock::now_ns)'s clock.
    pub fn touch(&self, event: &TouchEvent<'_>) {
        self.control(|c| c.handle_touch(event));
    }

    /// Feeds a platform gesture recogniser's callback (iOS) to the map.
    pub fn platform_gesture(&self, gesture: PlatformGesture, time_ns: u64) {
        self.control(|c| c.handle_platform_gesture(&gesture, time_ns));
    }

    /// Zooms by `delta` levels around `x`, `y` (logical px) for a mouse wheel or trackpad. `animated` suits wheel
    /// notches (quick notches accumulate); trackpads and high-resolution wheels pass `false` and small deltas.
    pub fn scroll_zoom(&self, delta: f64, x: f64, y: f64, animated: bool) {
        self.control(|c| c.scroll_zoom(delta, DVec2::new(x, y), animated));
    }

    /// Starts drawing into `source`, `width` × `height` physical pixels at `pixel_ratio` physical pixels per logical
    /// pixel (Android density, iOS scale). Returns immediately; the surface is created on the GPU thread.
    pub fn attach_surface(&self, source: SurfaceSource, width: u32, height: u32, pixel_ratio: f32) {
        self.control.lock().controller().set_viewport(viewport(width, height, pixel_ratio));
        self.shared.send(Msg::AttachSurface { map: self.id, source, width, height, pixel_ratio });
    }

    /// The surface changed size (rotation, window resize, split screen).
    pub fn resize(&self, width: u32, height: u32, pixel_ratio: f32) {
        self.control.lock().controller().set_viewport(viewport(width, height, pixel_ratio));
        self.shared.send(Msg::Resize { map: self.id, width, height, pixel_ratio });
    }

    /// Stops drawing and releases the surface. **Blocks** until the GPU thread has let go of it, so the host can
    /// destroy the native window as soon as this returns (Android `surfaceDestroyed` requires exactly this).
    pub fn detach_surface(&self) {
        let (done, wait) = crossbeam_channel::bounded(1);
        self.shared.send(Msg::DetachSurface { map: self.id, done });
        let _ = wait.recv();
    }

    /// Whether the map's frames can go into the host's UI frames ([`host_frame`](Self::host_frame)), once a surface is
    /// attached: on Android 14+ with Vulkan (through the compositor), and on a `CAMetalLayer`. Otherwise the map
    /// always shows frames itself.
    pub fn can_present_with_host(&self) -> bool {
        self.control.lock().composited
    }

    /// Hands the map's frame pacing to the host (`true`), or back to the engine (`false`, the default).
    ///
    /// A host-paced map shows frames only when the host asks, with [`host_frame`](Self::host_frame) for each of its
    /// own UI frames, and they reach the screen in the same transaction as the host's UI (the compositor's on
    /// Android, Core Animation's on Apple platforms): views the host places on the map (with
    /// [`marker_layout`](Self::marker_layout) for the same frame time) and the map move together, exactly. When it
    /// needs a frame the map sends [`Event::FrameWanted`]. The map's latency is then the UI's, so hosts pace maps only
    /// while they show views on them.
    pub fn set_host_paced(&self, host_paced: bool) {
        self.shared.send(Msg::SetHostPaced { map: self.id, on: host_paced });
    }

    /// Draws the frame for the host's UI frame at `frame_time_ns` (the display link's target time). Returns at once:
    /// [`HostFrame::wait`], later in the same run loop pass on the same thread, presents it with that thread's Core
    /// Animation transaction, so it reaches the screen with the views the pass moves. The map must be
    /// [host-paced](Self::set_host_paced) and [able to](Self::can_present_with_host).
    #[cfg(all(target_vendor = "apple", feature = "metal"))]
    pub fn host_frame(&self, frame_time_ns: u64) -> HostFrame {
        let (done, wait) = crossbeam_channel::bounded(1);
        self.shared.send(Msg::HostFrame { map: self.id, frame_time_ns, done });
        HostFrame(wait)
    }

    /// Draws the frame for the host's UI frame at `frame_time_ns` (Choreographer's frame time) into `transaction`,
    /// which the host then applies with that UI frame (`AttachedSurfaceControl.applyTransactionOnDraw`). Returns at
    /// once; [`HostFrame::wait`] before applying the transaction, and keep `transaction` alive until then. The map
    /// must be [host-paced](Self::set_host_paced) and [able to](Self::can_present_with_host).
    #[cfg(all(target_os = "android", feature = "vulkan"))]
    pub fn host_frame(&self, frame_time_ns: u64, transaction: crate::compositor::HostTransaction) -> HostFrame {
        let (done, wait) = crossbeam_channel::bounded(1);
        self.shared.send(Msg::HostFrame { map: self.id, frame_time_ns, transaction, done });
        HostFrame(wait)
    }

    /// Sets the colour drawn behind everything (sRGB, 0..1), in place of the style's bottom background layer.
    pub fn set_background(&self, rgba: [f32; 4]) {
        self.shared.send(Msg::SetBackground { map: self.id, rgba });
    }

    /// Renders the map offscreen once everything in view has loaded, or when `timeout` passes, whichever is first,
    /// and returns the pixels. **Blocks** the calling thread until then. Works without a surface: give a headless
    /// map its size with [`resize`](Self::resize). Camera animations aren't waited for; the picture shows the camera
    /// as it is when the tiles are in.
    pub fn snapshot(&self, timeout: Duration) -> Result<Snapshot, String> {
        let (done, wait) = crossbeam_channel::bounded(1);
        let timeout_ns = u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX);
        self.shared.send(Msg::Snapshot { map: self.id, timeout_ns, done });
        wait.recv().unwrap_or_else(|_| Err("the engine stopped".into()))
    }
}

/// The viewport of a surface `width` × `height` physical px at `pixel_ratio`.
pub(crate) fn viewport(width: u32, height: u32, pixel_ratio: f32) -> Viewport {
    let ratio = f64::from(pixel_ratio.max(0.1));
    Viewport::new(f64::from(width) / ratio, f64::from(height) / ratio, ratio)
}

impl Drop for Map {
    fn drop(&mut self) {
        let (done, wait) = crossbeam_channel::bounded(1);
        self.shared.send(Msg::DestroyMap { map: self.id, done });
        let _ = wait.recv();
    }
}
