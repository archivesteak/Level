//! The [`Engine`] (one per process) and [`Map`] handles (one per map view).

use std::collections::VecDeque;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Sender, unbounded};
use parking_lot::Mutex;

use crate::cache::DiskCache;
use crate::fetch::Fetcher;
use crate::gpu_thread::geojson::GeoJson;
use crate::gpu_thread::{self, Msg, OwnedTouch};
use crate::loader::Loader;
use crate::resources::Resources;
use crate::style::MapStyle;
use crate::surface::SurfaceSource;
use crate::worker::WorkerPool;
use level_geo::{Camera, DVec2, PlatformGesture, TouchEvent};
use level_render::{GeometryAllocator, GpuOptions, Image};
use level_text::{FontError, IconError, IconImage, VectorIcon};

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

/// Engine configuration.
pub struct EngineConfig {
    /// Where tiles are cached (the OS cache folder). `None` disables the disk cache.
    pub cache_dir: Option<PathBuf>,
    /// Disk cache size cap in bytes.
    pub cache_max_bytes: u64,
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
            .field("gpu", &self.gpu)
            .field("worker_threads", &self.worker_threads)
            .field("frame_clock", &self.frame_clock)
            .finish_non_exhaustive()
    }
}

impl EngineConfig {
    /// A configuration with defaults: 250 MB disk cache (if `cache_dir` is set), automatic backend, self-paced frames.
    pub fn new(fetcher: Arc<dyn Fetcher>) -> Self {
        Self {
            cache_dir: None,
            cache_max_bytes: 250 * 1024 * 1024,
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
    /// The GPU is ready; `backend` is e.g. "Vulkan" and `adapter` the GPU name.
    GpuReady {
        /// The graphics API in use.
        backend: String,
        /// The GPU's name.
        adapter: String,
    },
    /// The engine can't render (e.g. no usable GPU). Maps show nothing; the host should show a fallback.
    Failed {
        /// What went wrong.
        message: String,
    },
    /// A map presented its first complete frame (everything in view loaded and drawn): once after it gets a surface,
    /// and again after each new surface and each new style.
    FirstFrame(MapId),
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
}

impl Shared {
    pub(crate) fn send(&self, msg: Msg) {
        // The GPU thread only exits when the engine is dropped, so a failed send just means we're shutting down.
        let _ = self.commands.send(msg);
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
        let gpu_thread = gpu_thread::spawn(shared.clone(), inbox, config.gpu, config.frame_clock, allocator);
        Self { shared, gpu_thread: Some(gpu_thread) }
    }

    /// Creates a map showing `camera`. It draws nothing until a surface is attached, and only its background until
    /// a style is set.
    pub fn create_map(&self, camera: Camera) -> Map {
        let id = MapId(self.shared.next_map.fetch_add(1, Ordering::Relaxed));
        let camera = Arc::new(Mutex::new(camera.sanitized()));
        self.shared.send(Msg::CreateMap { map: id, camera: camera.clone() });
        Map { id, shared: self.shared.clone(), camera }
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
    /// The camera as of the last frame, written by the GPU thread.
    camera: Arc<Mutex<Camera>>,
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

    /// Replaces what the map draws. Tiles of the old style stop loading at once.
    pub fn set_style(&self, style: MapStyle) {
        self.shared.send(Msg::SetStyle { map: self.id, style: Box::new(style) });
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

    /// The camera as of the last frame drawn (or as last set).
    pub fn camera(&self) -> Camera {
        *self.camera.lock()
    }

    /// Moves the camera at once, stopping any animation or momentum.
    pub fn jump_to(&self, camera: Camera) {
        *self.camera.lock() = camera.sanitized();
        self.shared.send(Msg::JumpTo { map: self.id, camera });
    }

    /// Feeds a raw touch event (Android, desktop) to the map's gesture recogniser. Positions are logical px from the
    /// map's top-left; times are nanoseconds on [`clock::now_ns`](crate::clock::now_ns)'s clock.
    pub fn touch(&self, event: &TouchEvent<'_>) {
        self.shared.send(Msg::Touch { map: self.id, touch: OwnedTouch::new(event) });
    }

    /// Feeds a platform gesture recogniser's callback (iOS) to the map.
    pub fn platform_gesture(&self, gesture: PlatformGesture, time_ns: u64) {
        self.shared.send(Msg::Gesture { map: self.id, gesture, time_ns });
    }

    /// Zooms by `delta` levels around `x`, `y` (logical px) for a mouse wheel or trackpad. `animated` suits wheel
    /// notches (quick notches accumulate); trackpads and high-resolution wheels pass `false` and small deltas.
    pub fn scroll_zoom(&self, delta: f64, x: f64, y: f64, animated: bool) {
        self.shared.send(Msg::ScrollZoom { map: self.id, delta, anchor: DVec2::new(x, y), animated });
    }

    /// Starts drawing into `source`, `width` × `height` physical pixels at `pixel_ratio` physical pixels per logical
    /// pixel (Android density, iOS scale). Returns immediately; the surface is created on the GPU thread.
    pub fn attach_surface(&self, source: SurfaceSource, width: u32, height: u32, pixel_ratio: f32) {
        self.shared.send(Msg::AttachSurface { map: self.id, source, width, height, pixel_ratio });
    }

    /// The surface changed size (rotation, window resize, split screen).
    pub fn resize(&self, width: u32, height: u32, pixel_ratio: f32) {
        self.shared.send(Msg::Resize { map: self.id, width, height, pixel_ratio });
    }

    /// Stops drawing and releases the surface. **Blocks** until the GPU thread has let go of it, so the host can
    /// destroy the native window as soon as this returns (Android `surfaceDestroyed` requires exactly this).
    pub fn detach_surface(&self) {
        let (done, wait) = crossbeam_channel::bounded(1);
        self.shared.send(Msg::DetachSurface { map: self.id, done });
        let _ = wait.recv();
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

impl Drop for Map {
    fn drop(&mut self) {
        let (done, wait) = crossbeam_channel::bounded(1);
        self.shared.send(Msg::DestroyMap { map: self.id, done });
        let _ = wait.recv();
    }
}
