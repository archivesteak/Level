//! The GPU thread: owns the device, every map's surface, camera and tiles, and renders frames.
//!
//! All GPU work happens here (surface configure, uploads, drawing, snapshots). wgpu's `configure` waits for the whole
//! device to go idle, so funnelling everything through one thread avoids stalls and timeouts (docs/PLAN.md §4.1).
//!
//! A frame, per map that needs one: tick the camera (gestures, animations, momentum) to the frame time, resolve
//! sources, upload tiles that finished building (within a per-frame budget), work out which tiles the view needs and
//! which stand in for missing ones, then draw. Frames happen only while something changes; timers (a pending tap
//! confirmation, a tile retry) wake the thread without a frame.

mod accessibility;
pub(crate) mod geojson;
mod query;

pub use accessibility::MAX_ACCESSIBLE_FEATURES;

use std::any::Any;
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use level_core::bucket::{BuildSpec, Builder, Part};
use level_core::symbol::{SymbolResources, lock_atlas};
use level_geo::{ControllerEvent, CubicBezier, DVec2, Easing, TileCoverOptions, TileId, Transform};
use level_render::{
    Acquired, AtlasPage, BackendChoice, COLOR_FORMAT, Frame, FrameTile, FrameViews, GeometryAllocator, GeometryArena,
    GpuContext, GpuOptions, Image, LayerDraw, MapRenderer, MeshKind as RenderMesh, OffscreenTarget, PageWrite,
    Pipelines, SurfaceTarget, SymbolAtlases, SymbolCut, SymbolFrame, TILE_EXTENT, TileDraw,
};
use level_style::{Layer, LayerKind, Palette, Style, StyleChange};
use level_text::IconKind;

use crate::clock;
use crate::control::SharedControl;
use crate::engine::{self, Event, FrameClock, MapId, MapTap, Shared, Snapshot};
use crate::feature_state::{self, GpuVertexWriter, Restyle, SourceStates, StateJson, TileState};
use crate::loader::{Build, Done, LoadHandle, LoadRequest, Loaded};
use crate::location::PuckFrame;
use crate::markers::{Marker, MarkerId};
use crate::resources::Resources;
use crate::source::{self, Resolved};
use crate::style::{
    CompiledLayer, CompiledSource, CompiledStyle, DrawKind, FadeFrom, LayerUniforms, MapStyle, PaintFade, SourceTiles,
};
use crate::surface::SurfaceSource;
use crate::symbols::{DrawnTile, FrameInput, FrameMarkers, MapSymbols};
use crate::tiles::{BuiltTile, GpuUploader, Patch, ReadyTile, TileSet, UploadBudget, View};

/// The background before a style says otherwise: Level Light's land colour.
const DEFAULT_BACKGROUND: [f32; 4] = [0.953, 0.953, 0.953, 1.0];
/// Retry a source whose TileJSON couldn't be loaded after this long (doubling, capped).
const SOURCE_RETRY_NS: u64 = 2_000_000_000;
const SOURCE_RETRY_MAX_NS: u64 = 120_000_000_000;

/// Messages to the GPU thread.
pub(crate) enum Msg {
    CreateMap {
        map: MapId,
        control: SharedControl,
    },
    DestroyMap {
        map: MapId,
        done: Sender<()>,
    },
    AttachSurface {
        map: MapId,
        source: SurfaceSource,
        width: u32,
        height: u32,
        pixel_ratio: f32,
    },
    Resize {
        map: MapId,
        width: u32,
        height: u32,
        pixel_ratio: f32,
    },
    DetachSurface {
        map: MapId,
        done: Sender<()>,
    },
    SetBackground {
        map: MapId,
        rgba: [f32; 4],
    },
    SetStyle {
        map: MapId,
        style: Box<MapStyle>,
    },
    /// The map's style, edited at runtime ([`Map::add_layer_json`](crate::Map::add_layer_json) and the other edits),
    /// and what the edit changed.
    EditStyle {
        map: MapId,
        document: Arc<Style>,
        change: StyleChange,
    },
    SetTheme {
        map: MapId,
        theme: Option<String>,
        animated: bool,
    },
    SetLanguage {
        map: MapId,
        language: Option<String>,
    },
    /// Fonts or icons changed: maps lay out again the tiles that use them.
    ResourcesChanged,
    /// The map's camera or input changed (on the host's thread): it needs a frame.
    Wake {
        map: MapId,
    },
    TileLoaded {
        map: MapId,
        generation: u64,
        source: usize,
        tile: TileId,
        loaded: Loaded<BuiltTile>,
    },
    SourceLoaded {
        map: MapId,
        generation: u64,
        source: usize,
        loaded: Loaded<Resolved>,
    },
    /// Feature `key` of source `source` has state `state` now (none when it's empty).
    SetFeatureState {
        map: MapId,
        source: String,
        key: u64,
        state: StateJson,
    },
    /// New data for a GeoJSON source (`Map::set_geojson`).
    SetGeoJson {
        map: MapId,
        source: String,
        data: geojson::GeoJson,
    },
    /// A GeoJSON source's data was indexed (see [`geojson`]).
    GeoJsonIndexed {
        map: MapId,
        source: usize,
        request: u64,
        loaded: Loaded<Arc<level_core::geojson::GeoJsonIndex>>,
    },
    Snapshot {
        map: MapId,
        timeout_ns: u64,
        done: Sender<Result<Snapshot, String>>,
    },
    /// The features drawn in `region`, of `layers` (all when `None`).
    Query {
        map: MapId,
        region: crate::query::QueryRegion,
        layers: Option<Vec<String>>,
        done: Sender<Vec<crate::query::RenderedFeature>>,
    },
    /// The host drives the map's frames ([`Map::set_host_paced`](crate::Map::set_host_paced)).
    SetHostPaced {
        map: MapId,
        on: bool,
    },
    /// A frame of a host-paced map, for the host's UI frame at `frame_time_ns`.
    #[cfg(all(target_os = "android", feature = "vulkan"))]
    HostFrame {
        map: MapId,
        frame_time_ns: u64,
        transaction: crate::compositor::HostTransaction,
        done: Sender<HostFrameResult>,
    },
    /// A frame of a host-paced map, for the host's UI frame at `frame_time_ns`: drawn, and handed back to present.
    #[cfg(all(target_vendor = "apple", feature = "metal"))]
    HostFrame {
        map: MapId,
        frame_time_ns: u64,
        done: Sender<(HostFrameResult, Option<crate::apple::HostPresent>)>,
    },
    /// Icon surfaces come and go, and have frames (see [`crate::icon_surface`]).
    #[cfg(all(target_os = "android", feature = "vulkan"))]
    IconSurface(crate::icon_surface::IconSurfaceMsg),
    Vsync(u64),
    Pause(Sender<()>),
    Resume,
    /// Free what can be had again ([`Engine::trim`](crate::Engine::trim)).
    Trim,
    /// The host's network came or went ([`Engine::set_online`](crate::Engine::set_online)).
    Online(bool),
    Shutdown,
}

/// What a host frame did ([`Map::host_frame`](crate::Map::host_frame)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostFrameResult {
    /// The map's frame went into the host's transaction.
    pub presented: bool,
    /// The map wants another frame (it's moving or loading): keep driving frames.
    pub wants_more: bool,
}

/// Where a map draws on screen. One per map, so the variants' sizes don't matter.
#[allow(clippy::large_enum_variant)]
enum Target {
    /// A swapchain: frames are shown as they're presented.
    Swapchain(SurfaceTarget),
    /// Android's compositor: frames can go into the host's transactions (see [`crate::compositor`]).
    #[cfg(all(target_os = "android", feature = "vulkan"))]
    Compositor(crate::compositor::Compositor),
}

impl Target {
    fn resize(&mut self, ctx: &GpuContext, width: u32, height: u32) {
        match self {
            Target::Swapchain(target) => target.resize(ctx, width, height),
            #[cfg(all(target_os = "android", feature = "vulkan"))]
            Target::Compositor(compositor) => compositor.resize(ctx, width, height),
        }
    }
}

/// Where a frame goes once drawn.
enum Via {
    /// Shown as soon as it's done.
    Own,
    /// Into the host's transaction for its UI frame.
    #[cfg(all(target_os = "android", feature = "vulkan"))]
    Host(crate::compositor::HostTransaction),
    /// Into a drawable the host presents with its Core Animation transaction (`MapState::host_present`).
    #[cfg(all(target_vendor = "apple", feature = "metal"))]
    Host,
}

/// One source of one map.
struct SourceState {
    /// Unique per map for each (re)build of the source; load results carry it, so stale ones are dropped.
    generation: u64,
    resolved: Option<Resolved>,
    /// The TileJSON load in flight.
    pending: Option<LoadHandle>,
    retry_at_ns: Option<u64>,
    failures: u32,
    tiles: TileSet,
    /// Every tile the last frame wanted had arrived (ready, empty or bad).
    complete: bool,
    /// A GeoJSON source's data and index. (Its indexing uses `pending`, `retry_at_ns` and `failures`.)
    geojson: Option<geojson::GeoJsonState>,
    /// No layer draws it (one added at runtime, until a layer uses it; or removed): it loads nothing.
    idle: bool,
}

impl SourceState {
    /// Source `source` of `style`, with nothing loaded yet.
    fn new(generation: u64, style: &MapStyle, source: &CompiledSource) -> Self {
        let resolved = match &source.tiles {
            SourceTiles::Templates(urls) => {
                Some(Resolved::from_templates(urls.clone(), 0, 14).with_zoom_range(source.min_zoom, source.max_zoom))
            }
            SourceTiles::TileJson(_) | SourceTiles::GeoJson | SourceTiles::Removed => None,
        };
        Self {
            generation,
            resolved,
            pending: None,
            retry_at_ns: None,
            failures: 0,
            tiles: TileSet::default(),
            complete: false,
            geojson: geojson::state_for(style, source),
            idle: source.build.is_empty(),
        }
    }

    /// Everything the view wants from it has arrived (or it has nothing to draw).
    fn settled(&self) -> bool {
        self.idle || (self.resolved.is_some() && self.complete)
    }
}

impl Drop for SourceState {
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.cancel();
        }
    }
}

/// A snapshot waiting for its map to finish loading.
struct PendingSnapshot {
    deadline_ns: u64,
    done: Sender<Result<Snapshot, String>>,
}

/// A theme switch in progress: the palette cross-fades (`docs/STYLE.md` §11).
struct PaletteFade {
    from: Arc<Palette>,
    to: Arc<Palette>,
    /// Set by the first frame, so the fade starts when it's first shown.
    start_ns: Option<u64>,
    duration_ns: u64,
}

impl PaletteFade {
    /// The eased progress at `now_ns`, 0–1.
    fn progress(&mut self, now_ns: u64) -> f64 {
        let start = *self.start_ns.get_or_insert(now_ns);
        if self.duration_ns == 0 {
            return 1.0;
        }
        let t = (now_ns.saturating_sub(start) as f64 / self.duration_ns as f64).min(1.0);
        // Ease in and out: bezier(0.42, 0, 0.58, 1).
        Easing::CubicBezier(CubicBezier::new(0.42, 0.0, 0.58, 1.0)).ease(t)
    }
}

struct MapState {
    target: Option<Target>,
    /// The host drives this map's frames: the GPU thread draws it only when the host asks (or for a snapshot).
    host_paced: bool,
    /// A `FrameWanted` event went out since the last host frame.
    frame_wanted_sent: bool,
    /// The last frame drawn went into the host's transaction.
    #[cfg_attr(
        not(any(all(target_os = "android", feature = "vulkan"), all(target_vendor = "apple", feature = "metal"))),
        allow(dead_code)
    )]
    presented_host_frame: bool,
    /// The map's Metal layer, whose drawables present at once or in the host's transaction.
    #[cfg(all(target_vendor = "apple", feature = "metal"))]
    metal_layer: Option<crate::apple::PresentingLayer>,
    /// The last host frame, drawn, for the host to present.
    #[cfg(all(target_vendor = "apple", feature = "metal"))]
    host_present: Option<crate::apple::HostPresent>,
    /// The window a desktop surface draws on, kept alive until after the surface (so declared after it).
    surface_owner: Option<Box<dyn Any + Send>>,
    renderer: Option<MapRenderer>,
    /// Draws snapshots (a different format from the surface's).
    snapshot_renderer: Option<MapRenderer>,
    snapshots: Vec<PendingSnapshot>,
    /// Physical px.
    size: (u32, u32),
    pixel_ratio: f32,
    background: Option<[f32; 4]>,
    /// The camera and gestures, shared with the map's handle.
    control: SharedControl,
    /// The frame's camera and viewport, taken from `control` as the frame starts.
    transform: Transform,
    /// A gesture is in progress (a pointer down, a platform recogniser active), as the frame started.
    gesture_active: bool,
    /// An animation, momentum or spring is running, as the frame started.
    animating: bool,
    /// What the camera and gestures did since the last frame, for the host.
    events: Vec<ControllerEvent>,
    /// The markers as of the frame, and their generations (copied from `control` when they change).
    markers: Vec<(MarkerId, Arc<Marker>)>,
    marker_generation: (u64, u64),
    /// The location puck as of the frame (where it has glided to), if it's shown.
    puck: Option<PuckFrame>,
    /// A tap on a clickable marker, reported as it ended: the click that confirms it isn't also a map click.
    marker_tap: Option<DVec2>,
    style: Option<CompiledStyle>,
    /// The language labels show (`localized_name()`).
    language: Option<String>,
    /// The fonts and icon generations the tiles were built with.
    fonts_seen: u64,
    icons_seen: u64,
    sources: Vec<SourceState>,
    /// The palette this frame draws with: the style's, or a blend while a theme switch fades.
    palette: Arc<Palette>,
    palette_fade: Option<PaletteFade>,
    /// The last generation given to a source.
    generation: u64,
    dirty: bool,
    /// Frames are wanted until this is false (animations, uploads waiting).
    moving: bool,
    presented_complete: bool,
    /// The earliest timer: a tap confirmation, a tile or source retry.
    deadline_ns: Option<u64>,
    /// Labels and icons: placement state and the last frame's quads.
    symbols: MapSymbols,
    /// Labels are still settling (a placement pass is due, or they're fading).
    symbols_settling: bool,
    /// Feature state, by source id (see [`feature_state`]).
    feature_states: HashMap<String, SourceStates>,
    /// Features whose state changed since the last frame, by source id.
    state_changes: HashMap<String, rustc_hash::FxHashSet<u64>>,
    /// Some tile's features or labels are fading to a new state.
    state_fading: bool,
    /// The accessible features last reported, and whether the map changed since (see [`accessibility`]).
    accessible: Vec<crate::query::AccessibleFeature>,
    accessible_due: bool,
}

impl MapState {
    fn new(control: SharedControl) -> Self {
        let transform = control.lock().transform().clone();
        Self {
            target: None,
            host_paced: false,
            frame_wanted_sent: false,
            presented_host_frame: false,
            #[cfg(all(target_vendor = "apple", feature = "metal"))]
            metal_layer: None,
            #[cfg(all(target_vendor = "apple", feature = "metal"))]
            host_present: None,
            surface_owner: None,
            renderer: None,
            snapshot_renderer: None,
            snapshots: Vec::new(),
            size: (0, 0),
            pixel_ratio: 1.0,
            background: None,
            control,
            transform,
            gesture_active: false,
            animating: false,
            events: Vec::new(),
            markers: Vec::new(),
            marker_generation: (0, 0),
            puck: None,
            marker_tap: None,
            style: None,
            language: None,
            fonts_seen: 0,
            icons_seen: 0,
            sources: Vec::new(),
            palette: Arc::default(),
            palette_fade: None,
            generation: 0,
            dirty: true,
            moving: false,
            presented_complete: false,
            deadline_ns: None,
            symbols: MapSymbols::default(),
            symbols_settling: false,
            feature_states: HashMap::new(),
            state_changes: HashMap::new(),
            state_fading: false,
            accessible: Vec::new(),
            accessible_due: false,
        }
    }

    fn set_size(&mut self, width: u32, height: u32, pixel_ratio: f32) {
        let viewport = engine::viewport(width, height, pixel_ratio);
        self.size = (width, height);
        self.pixel_ratio = viewport.pixel_ratio as f32;
        // The controller's viewport was set by the handle: it goes by the latest size, this message may be older.
        self.transform.set_viewport(viewport);
        self.dirty = true;
    }

    /// Something changed and there's somewhere to show it: a surface, or a snapshot waiting.
    fn wants_frame(&self) -> bool {
        (self.dirty || self.moving) && (self.target.is_some() || !self.snapshots.is_empty())
    }

    /// The GPU thread's own frames draw this map: it isn't host-paced, or a snapshot waits (the host may not be
    /// drawing, say in the background).
    fn wants_own_frame(&self) -> bool {
        self.wants_frame() && (!self.host_paced || !self.snapshots.is_empty())
    }

    /// Every source is resolved, every tile the view wants has arrived, no theme switch, paint edit or feature state
    /// change is waiting or fading, and labels have settled.
    fn is_complete(&self) -> bool {
        self.palette_fade.is_none()
            && self.style.as_ref().is_none_or(|style| style.fades.is_empty())
            && !self.state_fading
            && self.state_changes.is_empty()
            && !self.symbols_settling
            && self.sources.iter().all(SourceState::settled)
    }

    /// A new generation for a source's loads.
    fn next_generation(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    /// Lets go of the surface, then of the window it was on.
    fn release_surface(&mut self) {
        #[cfg(all(target_vendor = "apple", feature = "metal"))]
        {
            // A drawable goes back before its layer.
            self.host_present = None;
            self.metal_layer = None;
        }
        self.target = None;
        self.control.lock().composited = false;
        self.surface_owner = None;
        self.presented_complete = false;
    }
}

struct GpuThread {
    shared: Arc<Shared>,
    inbox: Receiver<Msg>,
    clock: FrameClock,
    ctx: Option<GpuContext>,
    arena: GeometryArena,
    pipelines: HashMap<wgpu::TextureFormat, Arc<Pipelines>>,
    maps: BTreeMap<MapId, MapState>,
    /// The glyph and icon pages on the GPU, shared by every map.
    atlases: Option<SymbolAtlases>,
    /// Icon surfaces' readers and their copies into the atlas.
    #[cfg(all(target_os = "android", feature = "vulkan"))]
    icon_surfaces: crate::icon_surface::IconSurfaces,
    paused: bool,
    vsync_requested: bool,
    canary: Canary,
}

pub(crate) fn spawn(
    shared: Arc<Shared>,
    inbox: Receiver<Msg>,
    options: GpuOptions,
    clock: FrameClock,
    allocator: GeometryAllocator,
    canary: Canary,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("level-gpu".into())
        .spawn(move || {
            let mut thread = GpuThread {
                shared,
                inbox,
                clock,
                ctx: None,
                arena: GeometryArena::new(allocator),
                pipelines: HashMap::new(),
                maps: BTreeMap::new(),
                atlases: None,
                #[cfg(all(target_os = "android", feature = "vulkan"))]
                icon_surfaces: Default::default(),
                paused: false,
                vsync_requested: false,
                canary,
            };
            thread.init(&options);
            thread.run();
        })
        .expect("spawn GPU thread")
}

thread_local! {
    /// Each worker's reusable tile builder.
    static BUILDER: std::cell::RefCell<Builder> = std::cell::RefCell::new(Builder::new());
}

impl GpuThread {
    fn init(&mut self, options: &GpuOptions) {
        // Android: the extensions compositor presentation needs, where the device has them all.
        #[cfg(all(target_os = "android", feature = "vulkan"))]
        let options = &GpuOptions { vulkan_extensions: crate::compositor::VULKAN_EXTENSIONS, ..options.clone() };
        let vulkan = options.backend == BackendChoice::Vulkan;
        if vulkan {
            self.canary.arm();
        }
        let mut started = start_gpu(options);
        // Vulkan that won't start (its driver denied, failing or panicking, in setup or compiling the map's shaders)
        // makes way for OpenGL ES.
        let mut fallback = None;
        if vulkan && let Err(e) = &started {
            log::warn!("Vulkan didn't start ({e}): using OpenGL ES");
            fallback = Some(e.clone());
            started = start_gpu(&GpuOptions { backend: BackendChoice::Gles, ..options.clone() });
        }
        // Vulkan started, or showed it won't without taking the process down.
        self.canary.disarm();
        self.canary.presenting = vulkan && fallback.is_none();
        match started {
            Ok((ctx, pipelines)) => {
                // Before `GpuReady`, so hosts hearing of it can rely on this.
                #[cfg(all(target_os = "android", feature = "vulkan"))]
                {
                    let supported = crate::icon_surface::supported(&ctx);
                    self.shared
                        .icon_surfaces
                        .store(if supported { 1 } else { 2 }, std::sync::atomic::Ordering::Release);
                }
                self.atlases = Some(SymbolAtlases::new(&ctx));
                self.pipelines.insert(COLOR_FORMAT, pipelines);
                self.shared.push_event(Event::GpuReady {
                    backend: format!("{:?}", ctx.info.backend),
                    adapter: ctx.info.name.clone(),
                    fallback,
                });
                self.ctx = Some(ctx);
            }
            Err(e) => self.fail(e),
        }
    }

    fn fail(&self, message: String) {
        #[cfg(all(target_os = "android", feature = "vulkan"))]
        self.shared.icon_surfaces.store(2, std::sync::atomic::Ordering::Release);
        log::error!("Level can't render: {message}");
        self.shared.push_event(Event::Failed { message });
    }

    fn run(&mut self) {
        loop {
            // Drain everything queued before drawing, so a burst of input becomes one frame.
            let msg = if self.self_paced_frame_due() {
                match self.inbox.try_recv() {
                    Ok(msg) => Some(msg),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                }
            } else {
                let deadline = self.maps.values().filter_map(|m| m.deadline_ns).min();
                let received = match deadline {
                    Some(at) => {
                        let wait = Duration::from_nanos(at.saturating_sub(clock::now_ns()));
                        self.inbox.recv_timeout(wait)
                    }
                    None => self.inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
                };
                match received {
                    Ok(msg) => Some(msg),
                    Err(RecvTimeoutError::Timeout) => {
                        self.timers_due(clock::now_ns());
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            };
            match msg {
                Some(Msg::Shutdown) => return,
                Some(msg) => self.handle(msg),
                None => self.render_frame(clock::now_ns()),
            }
        }
    }

    fn self_paced_frame_due(&self) -> bool {
        matches!(self.clock, FrameClock::SelfPaced) && !self.paused && self.maps.values().any(MapState::wants_own_frame)
    }

    /// A timer went off: the maps whose deadline passed get a frame (which ticks the camera and retries tiles).
    fn timers_due(&mut self, now_ns: u64) {
        for state in self.maps.values_mut() {
            if state.deadline_ns.is_some_and(|at| at <= now_ns) {
                state.deadline_ns = None;
                state.dirty = true;
            }
        }
        self.schedule_frame();
    }

    fn schedule_frame(&mut self) {
        if self.paused {
            return;
        }
        // Host-paced maps that need a frame ask their host for one, once until it comes.
        for (&id, state) in &mut self.maps {
            if state.host_paced && state.wants_frame() && !state.frame_wanted_sent {
                state.frame_wanted_sent = true;
                self.shared.push_event(Event::FrameWanted(id));
            }
        }
        if self.vsync_requested {
            return;
        }
        if let FrameClock::External(requester) = &self.clock
            && self.maps.values().any(MapState::wants_own_frame)
        {
            self.vsync_requested = true;
            requester.request_vsync();
        }
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::CreateMap { map, control } => {
                self.maps.insert(map, MapState::new(control));
            }
            Msg::DestroyMap { map, done } => {
                self.maps.remove(&map);
                let _ = done.send(());
            }
            Msg::AttachSurface { map, source, width, height, pixel_ratio } => {
                self.attach(map, source, width, height, pixel_ratio);
            }
            Msg::Resize { map, width, height, pixel_ratio } => {
                if let (Some(ctx), Some(state)) = (&self.ctx, self.maps.get_mut(&map)) {
                    if let Some(target) = &mut state.target {
                        target.resize(ctx, width, height);
                    }
                    state.set_size(width, height, pixel_ratio);
                    self.shows_at_scale(pixel_ratio);
                }
            }
            Msg::DetachSurface { map, done } => {
                if let Some(state) = self.maps.get_mut(&map) {
                    state.release_surface();
                }
                let _ = done.send(());
            }
            Msg::SetBackground { map, rgba } => {
                if let Some(state) = self.maps.get_mut(&map) {
                    state.background = Some(rgba);
                    state.dirty = true;
                }
            }
            Msg::SetStyle { map, style } => {
                if let Some(state) = self.maps.get_mut(&map) {
                    set_style(state, &style, &self.shared.resources);
                }
            }
            Msg::EditStyle { map, document, change } => {
                if let Some(state) = self.maps.get_mut(&map) {
                    edit_style(state, document, &change, &self.shared.resources);
                }
            }
            Msg::SetTheme { map, theme, animated } => {
                if let Some(state) = self.maps.get_mut(&map) {
                    set_theme(state, theme.as_deref(), animated, &self.shared.resources);
                }
            }
            Msg::SetLanguage { map, language } => {
                if let Some(state) = self.maps.get_mut(&map) {
                    set_language(state, language, &self.shared.resources);
                }
            }
            Msg::ResourcesChanged => {
                for state in self.maps.values_mut() {
                    resources_changed(state, &self.shared.resources);
                    // Markers and the puck look their icons up every frame: whatever changed, they're drawn again.
                    if !state.markers.is_empty() || state.puck.is_some() {
                        state.dirty = true;
                    }
                }
            }
            Msg::Wake { map } => {
                if let Some(state) = self.maps.get_mut(&map) {
                    state.dirty = true;
                }
            }
            Msg::TileLoaded { map, generation, source, tile, loaded } => {
                if let Some(state) = self.maps.get_mut(&map)
                    && let Some(source) = state.sources.get_mut(source)
                    && source.generation == generation
                {
                    // Prefetched tiles wait for the next frame, unless they can stand in for missing ones now.
                    state.dirty |= source.tiles.loaded(tile, loaded, clock::now_ns());
                }
            }
            Msg::SourceLoaded { map, generation, source, loaded } => {
                if let Some(state) = self.maps.get_mut(&map)
                    && let Some(source) = state.sources.get_mut(source)
                    && source.generation == generation
                {
                    source.pending = None;
                    match loaded {
                        Loaded::Data { value, stale } => {
                            if stale {
                                log::info!("using a cached TileJSON (offline?)");
                            }
                            source.resolved = Some(value);
                            source.failures = 0;
                        }
                        Loaded::Empty => source_failed(source, "the TileJSON URL returned no content"),
                        Loaded::Unavailable(message) | Loaded::Corrupt(message) => source_failed(source, &message),
                    }
                    state.dirty = true;
                }
            }
            Msg::SetFeatureState { map, source, key, state: feature } => {
                if let Some(state) = self.maps.get_mut(&map) {
                    state.feature_states.entry(source.clone()).or_default().set(key, feature);
                    state.state_changes.entry(source).or_default().insert(key);
                    state.dirty = true;
                }
            }
            Msg::SetGeoJson { map, source, data } => {
                if let Some(state) = self.maps.get_mut(&map) {
                    geojson::set_data(state, &self.shared, map, &source, data);
                }
            }
            Msg::GeoJsonIndexed { map, source, request, loaded } => {
                if let Some(state) = self.maps.get_mut(&map) {
                    geojson::indexed(state, &self.shared, map, source, request, loaded);
                }
            }
            Msg::Snapshot { map, timeout_ns, done } => {
                let error = match (&self.ctx, self.maps.get_mut(&map)) {
                    (None, _) => Some("the GPU isn't available"),
                    (_, None) => Some("the map was destroyed"),
                    (_, Some(state)) if state.size.0 == 0 || state.size.1 == 0 => {
                        Some("the map has no size: attach a surface or call resize first")
                    }
                    (_, Some(state)) => {
                        let deadline_ns = clock::now_ns().saturating_add(timeout_ns);
                        state.snapshots.push(PendingSnapshot { deadline_ns, done: done.clone() });
                        state.dirty = true;
                        None
                    }
                };
                if let Some(error) = error {
                    let _ = done.send(Err(error.into()));
                }
            }
            Msg::Query { map, region, layers, done } => {
                let features = self.maps.get(&map).map_or_else(Vec::new, |state| {
                    let resources = self.shared.resources.symbols();
                    let icons = lock_atlas(&resources.icons);
                    let wanted = |layer: &level_style::Layer| layers.as_ref().is_none_or(|ids| ids.contains(&layer.id));
                    query::query(state, &icons, &region, clock::now_ns(), &wanted)
                });
                let _ = done.send(features);
            }
            Msg::SetHostPaced { map, on } => {
                if let Some(state) = self.maps.get_mut(&map) {
                    state.host_paced = on;
                    state.frame_wanted_sent = false;
                    state.dirty = true;
                }
            }
            #[cfg(all(target_os = "android", feature = "vulkan"))]
            Msg::HostFrame { map, frame_time_ns, transaction, done } => {
                let result = self.host_frame(map, frame_time_ns, Via::Host(transaction));
                let _ = done.send(result);
            }
            #[cfg(all(target_vendor = "apple", feature = "metal"))]
            Msg::HostFrame { map, frame_time_ns, done } => {
                let result = self.host_frame(map, frame_time_ns, Via::Host);
                let present = self.maps.get_mut(&map).and_then(|state| state.host_present.take());
                // Not waited for (the host gave up on it): the drawable goes back unshown.
                let _ = done.send((result, present));
            }
            #[cfg(all(target_os = "android", feature = "vulkan"))]
            Msg::IconSurface(msg) => {
                use crate::icon_surface::IconSurfaceMsg;
                match msg {
                    IconSurfaceMsg::Add(reader) => self.icon_surfaces.add(*reader),
                    IconSurfaceMsg::Drop(serial) => self.icon_surfaces.remove(serial),
                    IconSurfaceMsg::Frame(serial) if self.paused => self.icon_surfaces.defer(serial),
                    IconSurfaceMsg::Frame(serial) => self.icon_surface_frame(serial),
                }
            }
            Msg::Vsync(frame_time_ns) => {
                self.vsync_requested = false;
                self.render_frame(frame_time_ns);
            }
            Msg::Pause(done) => {
                self.paused = true;
                if let Some(ctx) = &self.ctx {
                    let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
                }
                let _ = done.send(());
            }
            Msg::Resume => {
                self.paused = false;
                self.maps.values_mut().for_each(|m| m.dirty = true);
                #[cfg(all(target_os = "android", feature = "vulkan"))]
                for serial in self.icon_surfaces.resume() {
                    self.icon_surface_frame(serial);
                }
            }
            Msg::Trim => {
                free_tiles(&mut self.maps, &mut self.arena, &self.shared, 0, 0);
                for state in self.maps.values_mut() {
                    state.snapshot_renderer = None;
                }
                log::info!(
                    "trimmed: {} KB of tiles left, their geometry {} KB in {} KB of buffers",
                    self.shared.tile_bytes.load(std::sync::atomic::Ordering::Relaxed) / 1024,
                    self.shared.geometry_used.load(std::sync::atomic::Ordering::Relaxed) / 1024,
                    self.shared.geometry_bytes.load(std::sync::atomic::Ordering::Relaxed) / 1024,
                );
            }
            Msg::Online(online) => {
                log::info!("{}", if online { "online: retrying what failed to load" } else { "offline" });
                if online {
                    // What failed is tried again now, its backoff forgotten: the maps with any get a frame.
                    for state in self.maps.values_mut() {
                        let mut retry = false;
                        for source in &mut state.sources {
                            retry |= source.tiles.retry_now() | source.retry_at_ns.take().is_some();
                            source.failures = 0;
                        }
                        state.dirty |= retry;
                    }
                    self.schedule_frame();
                }
            }
            Msg::Shutdown => {}
        }
        self.schedule_frame();
    }

    fn attach(&mut self, map: MapId, source: SurfaceSource, width: u32, height: u32, pixel_ratio: f32) {
        let Some(ctx) = &self.ctx else { return };
        let Some(state) = self.maps.get_mut(&map) else { return };
        state.release_surface();
        // Android 14+ on Vulkan: through the compositor, so the host can show frames with its UI.
        #[cfg(all(target_os = "android", feature = "vulkan"))]
        if let Some(compositor) = compositor_for(ctx, &source, width, height) {
            state.target = Some(Target::Compositor(compositor));
            state.control.lock().composited = true;
            state.set_size(width, height, pixel_ratio);
            self.shows_at_scale(pixel_ratio);
            return;
        }
        // A Metal layer's drawables can also present with the host's Core Animation transactions.
        #[cfg(all(target_vendor = "apple", feature = "metal"))]
        let metal_layer = match &source {
            // SAFETY: the host keeps the layer alive until it's attached (`SurfaceSource::metal_layer`).
            SurfaceSource::MetalLayer(layer) => unsafe { crate::apple::PresentingLayer::new(layer.0) },
            _ => None,
        };
        #[cfg(all(target_vendor = "apple", feature = "metal"))]
        let presents_with_host = metal_layer.is_some();
        #[cfg(not(all(target_vendor = "apple", feature = "metal")))]
        let presents_with_host = false;
        let target = source.create(&ctx.instance).and_then(|created| {
            let target = SurfaceTarget::new(ctx, created.surface, width, height).map_err(|e| e.to_string())?;
            Ok((target, created.owner))
        });
        match target {
            Ok((target, owner)) => {
                state.target = Some(Target::Swapchain(target));
                state.surface_owner = owner;
                #[cfg(all(target_vendor = "apple", feature = "metal"))]
                {
                    state.metal_layer = metal_layer;
                }
                state.control.lock().composited = presents_with_host;
                state.set_size(width, height, pixel_ratio);
                self.shows_at_scale(pixel_ratio);
            }
            Err(message) => {
                log::error!("can't draw on the map's surface: {message}");
                self.shared.push_event(Event::Failed { message });
            }
        }
    }

    /// A map shows at `pixel_ratio`: vector icons are redrawn for it if it's denser than any before.
    fn shows_at_scale(&mut self, pixel_ratio: f32) {
        let resources = &self.shared.resources;
        let generation = resources.icons_generation();
        resources.show_at_scale(pixel_ratio);
        if resources.icons_generation() != generation {
            for state in self.maps.values_mut() {
                resources_changed(state, resources);
            }
        }
    }

    /// Copies icon surface `serial`'s latest frame into its icon: the maps showing the icon draw again (and place
    /// labels again around markers whose icon changed size).
    #[cfg(all(target_os = "android", feature = "vulkan"))]
    fn icon_surface_frame(&mut self, serial: u64) {
        let (Some(ctx), Some(atlases)) = (&self.ctx, &mut self.atlases) else { return };
        let resources = self.shared.resources.symbols();
        let generation = self.shared.resources.icons_generation();
        let Some(shown) = self.icon_surfaces.frame(serial, ctx, atlases, &resources) else { return };
        // A style's symbols may show the icon too: those tiles are laid out again at a new size, and every map draws.
        let in_tiles = lock_atlas(&resources.icons).used_by_tiles(&shown.name);
        let resized_in_tiles = self.shared.resources.icons_generation() != generation;
        for state in self.maps.values_mut() {
            if resized_in_tiles {
                resources_changed(state, &self.shared.resources);
            }
            let in_markers = state.markers.iter().any(|(_, marker)| match &marker.content {
                crate::markers::MarkerContent::Icon { name, .. } => **name == *shown.name,
                crate::markers::MarkerContent::View { .. } => false,
            });
            // The puck notices its dot's new size itself (it looks its icons up every frame).
            let in_puck = state.puck.as_ref().is_some_and(|puck| {
                [&puck.style.dot_icon, &puck.style.heading_icon].into_iter().flatten().any(|name| **name == *shown.name)
            });
            if in_markers || in_tiles || in_puck {
                state.dirty = true;
            }
            if in_markers && shown.resized {
                state.symbols.markers_resized();
            }
        }
    }

    fn render_frame(&mut self, frame_time_ns: u64) {
        if self.paused {
            return;
        }
        let maps: Vec<(MapId, Via)> =
            self.maps.iter().filter(|(_, state)| state.wants_own_frame()).map(|(&id, _)| (id, Via::Own)).collect();
        let skipped = self.draw_maps(frame_time_ns, maps);
        if skipped && matches!(self.clock, FrameClock::SelfPaced) {
            // Occluded or minimised windows: don't spin.
            std::thread::sleep(Duration::from_millis(16));
        }
        self.schedule_frame();
    }

    /// Draws host-paced map `map` for the host's UI frame at `frame_time_ns`, shown as `via` says (a `Via::Host`).
    #[cfg(any(all(target_os = "android", feature = "vulkan"), all(target_vendor = "apple", feature = "metal")))]
    fn host_frame(&mut self, map: MapId, frame_time_ns: u64, via: Via) -> HostFrameResult {
        let Some(state) = self.maps.get_mut(&map) else { return HostFrameResult::default() };
        if self.paused || state.target.is_none() || !state.control.lock().composited {
            return HostFrameResult { presented: false, wants_more: state.wants_frame() };
        }
        state.frame_wanted_sent = false;
        // Nothing changed: the screen keeps the map as it is, and the host's frame goes without a map frame.
        if !state.wants_frame() {
            return HostFrameResult::default();
        }
        self.draw_maps(frame_time_ns, vec![(map, via)]);
        let state = self.maps.get(&map);
        let presented = state.is_some_and(|s| s.presented_host_frame);
        let wants_more = state.is_some_and(MapState::wants_frame);
        HostFrameResult { presented, wants_more }
    }

    /// Draws `maps` for `frame_time_ns`, each shown as its `Via` says. Returns whether a surface skipped the frame.
    fn draw_maps(&mut self, frame_time_ns: u64, maps: Vec<(MapId, Via)>) -> bool {
        let Some(ctx) = &self.ctx else { return false };
        let Some(atlases) = &mut self.atlases else { return false };
        let now_ns = clock::now_ns();
        let mut budget = UploadBudget::per_frame();
        let mut skipped = false;
        // Glyphs and icons that workers and the host added since the last frame go up first: tiles only arrive once
        // their glyphs are in the atlas.
        let resources = self.shared.resources.symbols();
        upload_atlases(ctx, atlases, &resources);
        let atlases = &*atlases;
        // The first present on Vulkan is watched by the canary (once armed, until a present goes through).
        let canary = &mut self.canary;
        if canary.presenting && maps.iter().any(|(id, _)| self.maps.get(id).is_some_and(|m| m.target.is_some())) {
            canary.arm();
        }
        for (id, via) in maps {
            let Some(state) = self.maps.get_mut(&id) else { continue };
            state.presented_host_frame = false;
            let loader = &self.shared.loader;
            let sender = &self.shared.commands;
            let stats = &self.shared.builds;
            let pipelines = &mut self.pipelines;
            let arena = &mut self.arena;
            let shared = &self.shared;
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                let online = shared.online.load(std::sync::atomic::Ordering::Relaxed);
                prepare(state, id, frame_time_ns, now_ns, online, loader, sender, stats, ctx, arena, &mut budget);
                // Before snapshots are served: whoever waits on one can read the attributions it shows.
                report_attributions(shared, id, state);
                place_symbols(state, &resources, frame_time_ns);
                // A host-paced map drawn for a snapshot isn't shown: the host shows its frames.
                let own_frame_of_host_paced = state.host_paced && matches!(via, Via::Own);
                let outcome = if state.target.is_some() && !own_frame_of_host_paced {
                    draw(ctx, arena, pipelines, atlases, state, via)
                } else {
                    DrawOutcome::Headless
                };
                serve_snapshots(ctx, arena, pipelines, atlases, state, now_ns);
                outcome
            }));
            report_camera(&self.shared, id, state, &resources, frame_time_ns);
            accessibility::report(&self.shared, id, state, &resources, now_ns);
            match outcome {
                Ok(DrawOutcome::Headless) => state.dirty = false,
                Ok(DrawOutcome::Presented { complete }) => {
                    state.dirty = false;
                    if canary.presenting {
                        canary.presenting = false;
                        canary.disarm();
                    }
                    if complete && !state.presented_complete {
                        state.presented_complete = true;
                        self.shared.push_event(Event::FirstFrame(id));
                    }
                }
                Ok(DrawOutcome::Retry) => {}
                Ok(DrawOutcome::Skipped) => skipped = true,
                Ok(DrawOutcome::Lost) => {
                    log::warn!("map {id:?}: surface lost; waiting for the host to attach a new one");
                    state.release_surface();
                }
                Err(_) => {
                    state.release_surface();
                    for snapshot in state.snapshots.drain(..) {
                        let _ = snapshot.done.send(Err("rendering panicked".into()));
                    }
                    self.shared
                        .push_event(Event::Failed { message: "rendering panicked; the map stopped drawing".into() });
                }
            }
        }
        // Glyphs this frame used stay put until the next; the rest may be evicted (unless tiles pin them).
        lock_atlas(&resources.glyphs).next_epoch();
        let max_bytes = self.shared.tile_cache_bytes.load(std::sync::atomic::Ordering::Relaxed);
        free_tiles(&mut self.maps, &mut self.arena, &self.shared, max_bytes, 1);
        skipped
    }
}

/// A compositor presenter on the Android window `source`, when this device and Android version support one.
#[cfg(all(target_os = "android", feature = "vulkan"))]
fn compositor_for(
    ctx: &GpuContext,
    source: &SurfaceSource,
    width: u32,
    height: u32,
) -> Option<crate::compositor::Compositor> {
    use raw_window_handle::RawWindowHandle;

    if !crate::compositor::available(ctx) {
        return None;
    }
    let SurfaceSource::Raw(raw) = source else { return None };
    let RawWindowHandle::AndroidNdk(window) = raw.window else { return None };
    // SAFETY: the host keeps the window alive until `detach_surface` returns (`SurfaceSource::raw`), and `available`
    // was checked.
    match unsafe { crate::compositor::Compositor::new(ctx, window.a_native_window, width, height) } {
        Ok(compositor) => {
            log::info!("presenting through the compositor");
            Some(compositor)
        }
        Err(e) => {
            log::warn!("can't present through the compositor ({e}); using a swapchain");
            None
        }
    }
}

/// Tells the host what map `map`'s camera and gestures did: one `CameraChanged` per frame (the last reason), idles,
/// clicks and long presses, in order. A tap on a clickable icon marker is a `MarkerClick` as soon as it ends (a
/// second tap could still make it a double tap, which zooms as usual), and not also a click on the map.
fn report_camera(shared: &Shared, map: MapId, state: &mut MapState, resources: &SymbolResources, now_ns: u64) {
    let mut changed = None;
    // A tap's features: those of the interactive layers under it.
    let interactive = state.style.as_ref().is_some_and(|s| s.style.document().layers().iter().any(|l| l.interactive));
    let tap = |state: &MapState, position| {
        let features = if interactive {
            let region = crate::query::QueryRegion::Point { position, radius: query::TAP_RADIUS_PX };
            query::query(state, &lock_atlas(&resources.icons), &region, now_ns, &|layer| layer.interactive)
        } else {
            Vec::new()
        };
        MapTap { map, position, coordinate: state.transform.unproject(position), features }
    };
    let events: Vec<ControllerEvent> = state.events.drain(..).collect();
    for event in events {
        let event = match event {
            ControllerEvent::CameraChanged(reason) => {
                changed = Some(reason);
                continue;
            }
            ControllerEvent::Idle => Event::CameraIdle(map),
            ControllerEvent::TapUp { position } => {
                let Some(marker) = state.symbols.marker_at(position) else {
                    state.marker_tap = None;
                    continue;
                };
                state.marker_tap = Some(position);
                Event::MarkerClick { map, marker }
            }
            ControllerEvent::Tap { position } if state.marker_tap.take() == Some(position) => continue,
            ControllerEvent::Tap { position } => Event::Click(tap(state, position)),
            ControllerEvent::LongPress { position } => Event::LongPress(tap(state, position)),
        };
        if let Some(reason) = changed.take() {
            shared.push_event(Event::CameraChanged { map, reason });
        }
        shared.push_event(event);
    }
    if let Some(reason) = changed {
        shared.push_event(Event::CameraChanged { map, reason });
    }
}

/// Keeps the attributions of the sources map `map` draws up to date for its handle, and tells the host when they
/// change: each drawn source's `attribution` from the style, or else its TileJSON's, in style order, each once.
fn report_attributions(shared: &Shared, map: MapId, state: &MapState) {
    let mut list: Vec<&str> = Vec::new();
    if let Some(style) = &state.style {
        for (spec, source) in style.sources.iter().zip(&state.sources) {
            if source.idle {
                continue;
            }
            let resolved = || source.resolved.as_ref()?.attribution.as_deref();
            if let Some(text) = spec.attribution.as_deref().or_else(resolved)
                && !list.contains(&text)
            {
                list.push(text);
            }
        }
    }
    let mut control = state.control.lock();
    if !control.attributions.iter().map(String::as_str).eq(list.iter().copied()) {
        let attributions: Vec<String> = list.into_iter().map(str::to_string).collect();
        control.attributions.clone_from(&attributions);
        drop(control);
        shared.push_event(Event::AttributionsChanged { map, attributions });
    }
}

/// Writes the glyphs and icons queued since the last frame into the GPU's atlas pages.
pub(crate) fn upload_atlases(ctx: &GpuContext, atlases: &mut SymbolAtlases, resources: &SymbolResources) {
    let (page_size, glyphs) = {
        let mut atlas = lock_atlas(&resources.glyphs);
        (atlas.config().page_size, atlas.take_uploads())
    };
    if !glyphs.is_empty() {
        atlases.upload_glyphs(ctx, page_size, &glyphs);
    }
    let (page_size, icons) = {
        let mut atlas = lock_atlas(&resources.icons);
        (atlas.page_size(), atlas.take_uploads())
    };
    for upload in &icons {
        let page = match upload.kind {
            IconKind::Color => AtlasPage::ColorIcon(upload.page),
            IconKind::Sdf => AtlasPage::SdfIcon(upload.page),
        };
        let write = PageWrite {
            page,
            page_size,
            x: upload.x,
            y: upload.y,
            width: upload.width,
            height: upload.height,
            data: &upload.data,
        };
        if let Err(e) = atlases.write(ctx, &write) {
            log::warn!("an icon couldn't be uploaded: {e}");
        }
    }
}

/// Indexes, places and lays out the map's labels and icons for this frame (see [`MapSymbols`]).
fn place_symbols(state: &mut MapState, resources: &SymbolResources, frame_time_ns: u64) {
    let Some(style) = &state.style else {
        state.symbols_settling = false;
        return;
    };
    let tiles: Vec<DrawnTile<'_>> = state
        .sources
        .iter()
        .enumerate()
        .flat_map(|(source, s)| {
            s.tiles.draw_list().filter_map(move |(tile, ready)| DrawnTile::new(source as u32, tile, ready))
        })
        .collect();
    let icons = lock_atlas(&resources.icons);
    let markers = FrameMarkers { list: &state.markers, generation: state.marker_generation };
    let input = FrameInput {
        transform: &state.transform,
        style,
        palette: &state.palette,
        tiles,
        icons: &icons,
        now_ns: frame_time_ns,
        moving: state.animating || state.gesture_active,
        loading: !state.sources.iter().all(SourceState::settled),
        markers,
        puck: state.puck.as_ref(),
    };
    let fading = state.symbols.update(&input);
    drop(icons);
    // View markers' layout reads collision fades from here.
    if state.markers.iter().any(|(_, m)| m.collision.is_some()) {
        let fades = state.symbols.marker_fades(&markers, frame_time_ns);
        state.control.lock().markers.set_fades(fades);
    }
    state.symbols_settling = state.symbols.is_settling(frame_time_ns);
    state.moving |= fading;
}

fn source_failed(source: &mut SourceState, message: &str) {
    source.failures += 1;
    let delay = SOURCE_RETRY_NS.saturating_mul(1 << (source.failures - 1).min(6)).min(SOURCE_RETRY_MAX_NS);
    log::warn!("can't load a source's TileJSON ({message}); retrying in {} s", delay / 1_000_000_000);
    source.retry_at_ns = Some(clock::now_ns().saturating_add(delay));
}

/// What workers built, for tests and diagnostics.
#[derive(Debug, Default)]
pub(crate) struct BuildStats {
    /// Whole tiles.
    pub tiles: AtomicU64,
    /// Patches: some style layers of a tile, after a runtime edit.
    pub patches: AtomicU64,
    /// Style layers, over both.
    pub layers: AtomicU64,
}

/// The worker step that builds tile `tile_zoom`/… with `spec`, evaluating its paint and laying out its labels at
/// `eval_zoom`: the whole tile, or a patch of only the style layers `layers` (their keys). Paint that reads feature
/// state reads `states` (the source's, and their generation). `stats` counts it.
fn tile_build(
    spec: &Arc<BuildSpec>,
    layers: Option<Arc<[u32]>>,
    allocator: GeometryAllocator,
    tile_zoom: u8,
    eval_zoom: u8,
    states: Option<(Arc<level_core::state::StateTable>, u64)>,
    stats: Arc<BuildStats>,
) -> Build<BuiltTile> {
    let (spec, patch) = match layers {
        None => (spec.clone(), None),
        Some(layers) => {
            let only: Vec<_> = spec.layers.iter().filter(|layer| layers.contains(&layer.layer)).cloned().collect();
            // A layer the spec doesn't have may have had labels: they go.
            let symbols = only.len() < layers.len()
                || only.iter().any(|layer| matches!(layer.kind, level_core::bucket::LayerBuildKind::Symbol(_)));
            let spec = BuildSpec {
                layers: only,
                palette: spec.palette.clone(),
                symbols: spec.symbols.clone(),
                language: spec.language.clone(),
            };
            (Arc::new(spec), Some(Patch { layers, symbols }))
        }
    };
    Arc::new(move |_, bytes| {
        let (table, state_generation) = match &states {
            Some((table, generation)) => (Some(&**table), *generation),
            None => (None, 0),
        };
        let mut buckets = BUILDER
            .with(|builder| {
                builder.borrow_mut().build_with_states(&spec, bytes, tile_zoom, f64::from(eval_zoom), table)
            })
            .map_err(|e| e.to_string())?;
        // Copies of the vertices state changes repaint, taken before they go to the GPU.
        let state = TileState::built(&mut buckets);
        let counter = if patch.is_some() { &stats.patches } else { &stats.tiles };
        counter.fetch_add(1, Ordering::Relaxed);
        stats.layers.fetch_add(spec.layers.len() as u64, Ordering::Relaxed);
        let symbols = (!buckets.symbols.is_empty()).then(|| Arc::new(buckets.symbols));
        // In `mesh_index` order.
        let meshes = Box::new([
            allocator.prepare(RenderMesh::Fill, buckets.fill.vertices, buckets.fill.indices),
            allocator.prepare(RenderMesh::FillPaint, buckets.fill_paint.vertices, buckets.fill_paint.indices),
            allocator.prepare(RenderMesh::Line, buckets.line.vertices, buckets.line.indices),
            allocator.prepare(RenderMesh::LinePaint, buckets.line_paint.vertices, buckets.line_paint.indices),
            allocator.prepare(RenderMesh::Circle, buckets.circle.vertices, buckets.circle.indices),
            allocator.prepare(RenderMesh::CirclePaint, buckets.circle_paint.vertices, buckets.circle_paint.indices),
        ]);
        let build = crate::tiles::next_build();
        // A whole tile keeps its bytes for rendered-feature queries; a patch goes into a ready tile that has them.
        let data = patch.is_none().then(|| Arc::from(bytes));
        let patch = patch.clone();
        Ok(BuiltTile {
            meshes,
            layers: buckets.layers,
            symbols,
            data,
            eval_zoom,
            build,
            patch,
            state,
            state_generation,
        })
    })
}

fn set_style(state: &mut MapState, style: &MapStyle, resources: &Resources) {
    state.sources.clear(); // cancels every load of the old style
    state.symbols.clear();
    // Feature state belongs to the sources, which are new.
    state.feature_states.clear();
    state.state_changes.clear();
    state.state_fading = false;
    state.fonts_seen = resources.fonts_generation();
    state.icons_seen = resources.icons_generation();
    let compiled = CompiledStyle::compile(style, &resources.symbols(), state.language.as_deref());
    for source in &compiled.sources {
        let generation = state.next_generation();
        state.sources.push(SourceState::new(generation, style, source));
    }
    state.palette = compiled.palette.clone();
    state.palette_fade = None;
    state.style = Some(compiled);
    state.presented_complete = false;
    state.dirty = true;
}

/// Shows `document`, the map's style edited at runtime (`docs/STYLE.md` §13), redoing only what `change` needs:
///
/// - **Paint**: new uniforms, blended from the old values over the layer's transition. No tile work; labels stay put.
/// - **Layout**, or a layer added: the tiles in view build that layer again, alone (a patch), and draw their old
///   buckets until it's uploaded. A layer that's now hidden just has its buckets dropped, and an edit of what isn't
///   built (`interactive`, `accessibility`, `transition`, how labels collide) only places the labels again.
/// - A layer removed: its buckets are dropped. A source removed: its tiles.
/// - A source added: nothing, until a layer uses it (sources no layer draws load nothing).
fn edit_style(state: &mut MapState, document: Arc<Style>, change: &StyleChange, resources: &Resources) {
    let Some(old) = state.style.take() else {
        // The map had no style: the edit was made to an empty one, which draws nothing.
        set_style(state, &MapStyle::from_document(document), resources);
        return;
    };
    let style = old.style.edited(document);
    let mut slots = old.slots.clone();
    let (added, removed) = match change {
        StyleChange::LayerAdded { index, .. } => (Some(slots.layer_added(*index)), None),
        StyleChange::LayerRemoved { index, .. } => (None, slots.layer_removed(*index)),
        _ => (None, None),
    };
    let mut compiled = CompiledStyle::compile_with(&style, slots, &resources.symbols(), state.language.as_deref());
    compiled.fades = old.fades.clone();
    // A source added gets a place (after the others, or the one it had), and one removed stays empty in its place.
    let restarted = match change {
        StyleChange::SourceAdded { source } | StyleChange::SourceRemoved { source } => compiled.slots.source(source),
        _ => None,
    };
    for (index, source) in compiled.sources.iter().enumerate() {
        if index >= state.sources.len() || restarted == Some(index) {
            let generation = state.next_generation();
            let fresh = SourceState::new(generation, &style, source);
            match state.sources.get_mut(index) {
                Some(slot) => *slot = fresh,
                None => state.sources.push(fresh),
            }
        }
    }
    if let StyleChange::SourceRemoved { source } = change {
        state.feature_states.remove(source);
        state.state_changes.remove(source);
    }
    match change {
        StyleChange::Paint { layer } | StyleChange::Layout { layer } => {
            let key = compiled.style.document().layer_index(layer).map(|index| compiled.slots.layers[index]);
            if let Some(key) = key {
                let paint = matches!(change, StyleChange::Paint { .. });
                layer_edited(state, &old, &mut compiled, key, paint);
            }
        }
        StyleChange::LayerAdded { .. } => {
            if let Some((source, key)) = added.and_then(|key| Some((drawn_source(compiled.layer(key)?)?, key))) {
                rebuild_layer(state, source, key);
            }
        }
        StyleChange::LayerRemoved { .. } => {
            if let Some((source, key)) = removed.and_then(|key| Some((drawn_source(old.layer(key)?)?, key))) {
                state.sources[source].tiles.drop_layers(&[key]);
                compiled.fades.retain(|fade| fade.key != key);
            }
            // Labels it held back can show now.
            state.symbols.restyled();
        }
        _ => {}
    }
    state.style = Some(compiled);
    state.dirty = true;
}

/// The paint (`paint`) or layout of the layer with key `key` changed from `old` to `compiled`.
fn layer_edited(state: &mut MapState, old: &CompiledStyle, compiled: &mut CompiledStyle, key: u32, paint: bool) {
    let (before, after) = (old.layer(key), compiled.layer(key).cloned());
    let style = compiled.style.clone();
    let old_layer = before.and_then(|l| old.style.document().layers().get(l.index as usize));
    let new_layer = after.as_ref().and_then(|l| style.document().layers().get(l.index as usize));
    // A paint edit that changes what's drawn (an outline added or taken away) needs the layer built again.
    let draws_the_same = before.map(|l| l.draw) == after.as_ref().map(|l| l.draw);
    if paint && draws_the_same {
        let (Some(old_layer), Some(new_layer)) = (old_layer, new_layer) else { return };
        let from = match old.fade(key) {
            Some(fade) => fade.frozen(Arc::new(old_layer.clone())),
            None => FadeFrom::Layer(Arc::new(old_layer.clone())),
        };
        compiled.fades.retain(|fade| fade.key != key);
        let duration = style.document().layer_transition_ms(new_layer);
        compiled.fades.extend(PaintFade::new(key, from, duration));
        return;
    }
    compiled.fades.retain(|fade| fade.key != key);
    let symbols = [old_layer, new_layer].into_iter().flatten().any(|l| matches!(l.kind, LayerKind::Symbol(_)));
    if symbols {
        // Labels are placed again, with what changed.
        state.symbols.restyled();
    }
    if draws_the_same && old_layer.zip(new_layer).is_some_and(|(a, b)| builds_the_same(a, b)) {
        return;
    }
    match (before.and_then(drawn_source), after.as_ref().and_then(drawn_source)) {
        (_, Some(source)) => rebuild_layer(state, source, key),
        // Hidden now.
        (Some(source), None) => state.sources[source].tiles.drop_layers(&[key]),
        (None, None) => {}
    }
}

/// Has the tiles of source `source` build the layer with key `key` again, alone.
fn rebuild_layer(state: &mut MapState, source: usize, key: u32) {
    let generation = state.next_generation();
    let Some(source) = state.sources.get_mut(source) else { return };
    // Loads in flight were started with the old build step: their results are dropped, and they start again.
    source.generation = generation;
    source.tiles.rebuild_layers(&[key]);
}

/// The source a drawn layer builds from (none for backgrounds).
fn drawn_source(layer: &CompiledLayer) -> Option<usize> {
    match layer.draw {
        DrawKind::Background => None,
        DrawKind::Fill { source, .. }
        | DrawKind::Line { source, .. }
        | DrawKind::Symbol { source }
        | DrawKind::Circle { source, .. } => Some(source),
    }
}

/// Whether two versions of a layer build the same buckets: they differ at most in what isn't built (whether it's
/// interactive, its accessibility label, its transition, and for labels, how they collide).
fn builds_the_same(a: &Layer, b: &Layer) -> bool {
    let mut b = b.clone();
    b.interactive = a.interactive;
    b.accessibility.clone_from(&a.accessibility);
    b.transition_ms = a.transition_ms;
    if let (LayerKind::Symbol(a), LayerKind::Symbol(b)) = (&a.kind, &mut b.kind) {
        b.layout.allow_overlap = a.layout.allow_overlap;
        b.layout.ignore_placement = a.layout.ignore_placement;
        b.layout.optional = a.layout.optional;
    }
    *a == b
}

/// Shows the style in another theme (`docs/STYLE.md` §6, §11): when `animated`, the palette cross-fades over the
/// style's transition. Tiles keep their geometry, since per-feature colours that pick a token hold the token; only
/// sources whose tiles bake palette colours in are rebuilt, and they keep drawing until then.
fn set_theme(state: &mut MapState, theme: Option<&str>, animated: bool, resources: &Resources) {
    let Some(old) = &state.style else { return };
    if old.style.theme() == theme {
        return;
    }
    // The same document, so the same sources in the same order; later loads build with the new specs.
    let style = old.style.clone().with_theme(theme);
    let compiled = old.recompile(&style, &resources.symbols(), state.language.as_deref());
    refresh_sources(state, &compiled, |spec| spec.bakes_palette);
    let duration_ns = if animated { u64::from(compiled.style.document().transition_ms()) * 1_000_000 } else { 0 };
    state.palette_fade = (duration_ns > 0).then(|| PaletteFade {
        from: state.palette.clone(),
        to: compiled.palette.clone(),
        start_ns: None,
        duration_ns,
    });
    if state.palette_fade.is_none() {
        state.palette = compiled.palette.clone();
    }
    state.style = Some(compiled);
    state.dirty = true;
}

/// Rebuilds the tiles of the sources of `compiled` (the map's style, recompiled) that `rebuild` picks. Their tiles in
/// view keep drawing until the rebuilds are uploaded.
fn refresh_sources(state: &mut MapState, compiled: &CompiledStyle, rebuild: impl Fn(&CompiledSource) -> bool) {
    for index in 0..state.sources.len() {
        if compiled.sources.get(index).is_some_and(&rebuild) {
            let generation = state.next_generation();
            let source = &mut state.sources[index];
            source.generation = generation;
            source.tiles.refresh();
        }
    }
}

/// Shows labels in `language`: sources whose labels use `localized_name()` are rebuilt.
fn set_language(state: &mut MapState, language: Option<String>, resources: &Resources) {
    if state.language == language {
        return;
    }
    state.language = language;
    let Some(old) = &state.style else { return };
    let compiled = old.recompile(&old.style, &resources.symbols(), state.language.as_deref());
    refresh_sources(state, &compiled, |spec| spec.uses_language);
    state.style = Some(compiled);
    state.presented_complete = false;
    state.dirty = true;
}

/// Fonts or icons changed: sources whose labels use them are rebuilt (with the new fonts).
fn resources_changed(state: &mut MapState, resources: &Resources) {
    let (fonts, icons) = (resources.fonts_generation(), resources.icons_generation());
    let (fonts_changed, icons_changed) = (fonts != state.fonts_seen, icons != state.icons_seen);
    state.fonts_seen = fonts;
    state.icons_seen = icons;
    if !(fonts_changed || icons_changed) {
        return;
    }
    let Some(old) = &state.style else { return };
    let compiled = old.recompile(&old.style, &resources.symbols(), state.language.as_deref());
    refresh_sources(state, &compiled, |spec| (fonts_changed && spec.uses_fonts) || (icons_changed && spec.uses_icons));
    state.style = Some(compiled);
    state.presented_complete = false;
    state.dirty = true;
}

/// Advances a theme cross-fade to `frame_time_ns`. Returns whether it's still fading.
fn fade_palette(state: &mut MapState, frame_time_ns: u64) -> bool {
    let Some(fade) = &mut state.palette_fade else { return false };
    let t = fade.progress(frame_time_ns);
    if t >= 1.0 {
        state.palette = fade.to.clone();
        state.palette_fade = None;
        return false;
    }
    state.palette = Arc::new(Palette::lerp(&fade.from, &fade.to, t as f32));
    true
}

/// Everything before drawing: camera, sources, uploads and tile choice. Sets the map's timers and `moving`.
#[allow(clippy::too_many_arguments)]
/// Offline (`online` false), failed loads set no timer: they're tried again when the map draws anyway, or once the host
/// is back online ([`Msg::Online`]).
fn prepare(
    state: &mut MapState,
    id: MapId,
    frame_time_ns: u64,
    now_ns: u64,
    online: bool,
    loader: &crate::loader::Loader,
    sender: &Sender<Msg>,
    stats: &Arc<BuildStats>,
    ctx: &GpuContext,
    arena: &mut GeometryArena,
    budget: &mut UploadBudget,
) {
    // The frame's camera, and where a fling or animation will end (prefetched).
    let (mut deadline, predicted, gliding) = {
        let mut control = state.control.lock();
        control.tick(frame_time_ns);
        let generation = control.markers.generation();
        if generation != state.marker_generation {
            state.marker_generation = generation;
            state.markers.clear();
            state.markers.extend(control.markers.list().map(|(id, marker)| (id, marker.clone())));
        }
        // The puck where it has glided to by the frame's time; while it glides, frames keep coming.
        state.puck = control.puck.frame(frame_time_ns);
        let gliding = control.puck.gliding(frame_time_ns);
        let controller = control.controller();
        state.events.extend(controller.drain_events());
        state.transform.clone_from(controller.transform());
        state.animating = controller.is_animating();
        state.gesture_active = controller.is_gesture_active();
        let predicted = Some(controller.predicted_camera())
            .filter(|camera| state.animating && camera != controller.camera())
            .map(|camera| Transform::new(camera, *controller.viewport()));
        (controller.next_deadline(), predicted, gliding)
    };
    let animating = state.animating;
    let mut waiting_uploads = false;
    let transform = state.transform.clone();
    let data_zoom = transform.camera().zoom.floor().clamp(0.0, 30.0) as u8;
    let palette_fading = fade_palette(state, frame_time_ns);
    let paint_fading = state.style.as_mut().is_some_and(|style| style.advance_fades(frame_time_ns));
    let fading = palette_fading || paint_fading;
    let allocator = arena.allocator().clone();
    let mut uploader = GpuUploader { ctx, arena, budget };

    for (index, source) in state.sources.iter_mut().enumerate() {
        let Some(style) = &state.style else { break };
        let spec = &style.sources[index];
        // A source no layer draws loads nothing (one added at runtime, until a layer uses it).
        source.idle = spec.build.is_empty();
        if source.idle {
            source.tiles.clear();
            continue;
        }
        let generation = source.generation;
        // Resolve the source (TileJSON), retrying on failure.
        if source.resolved.is_none()
            && source.pending.is_none()
            && let SourceTiles::TileJson(url) = &spec.tiles
        {
            if source.retry_at_ns.is_none_or(|at| now_ns >= at) {
                source.retry_at_ns = None;
                let unix_s =
                    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                let request =
                    LoadRequest { key: source::tilejson_key(&spec.id, unix_s), url: url.clone(), priority: i32::MAX };
                let (min_zoom, max_zoom) = (spec.min_zoom, spec.max_zoom);
                let build: Build<Resolved> = Arc::new(move |_, bytes| {
                    Resolved::from_tilejson(bytes).map(|r| r.with_zoom_range(min_zoom, max_zoom))
                });
                let sender = sender.clone();
                let done: Done<Resolved> = Arc::new(move |loaded| {
                    let _ = sender.send(Msg::SourceLoaded { map: id, generation, source: index, loaded });
                });
                source.pending = Some(loader.load(request, build, done));
            } else if let Some(at) = source.retry_at_ns
                && online
            {
                deadline = Some(deadline.map_or(at, |d| d.min(at)));
            }
        }
        // A GeoJSON source indexes its data (again, when it's new).
        if let Some(at) = geojson::prepare(source, style, index, id, now_ns, loader, sender)
            && online
        {
            deadline = Some(deadline.map_or(at, |d| d.min(at)));
        }
        let Some(resolved) = &source.resolved else { continue };
        let geojson_index = source.geojson.as_ref().and_then(|g| g.index().cloned());
        let states = state.feature_states.get(&spec.id).map(|s| (s.table.clone(), s.generation));
        source.tiles.set_state_generation(states.as_ref().map_or(0, |(_, generation)| *generation));

        let options = TileCoverOptions {
            min_zoom: resolved.min_zoom,
            max_zoom: resolved.max_zoom,
            ..TileCoverOptions::default()
        };
        let mut load = |tile: TileId, eval_zoom: u8, priority: i32, layers: Option<Arc<[u32]>>| {
            let sender = sender.clone();
            let done: Done<BuiltTile> = Arc::new(move |loaded| {
                let _ = sender.send(Msg::TileLoaded { map: id, generation, source: index, tile, loaded });
            });
            let states = states.clone();
            let build = tile_build(&spec.build, layers, allocator.clone(), tile.z, eval_zoom, states, stats.clone());
            if let Some(data) = &geojson_index {
                return geojson::load_tile(loader, data, tile, priority, build, done);
            }
            let request = LoadRequest {
                key: resolved.cache_key(&spec.id, tile.z, tile.x, tile.y),
                url: resolved.url(tile.z, tile.x, tile.y),
                priority,
            };
            loader.load(request, build, done)
        };
        let view = View {
            transform: &transform,
            predicted: predicted.as_ref(),
            options: &options,
            // Labels keep their spacing on screen: over-zoomed tiles are laid out again for each zoom level.
            overzoom_eval: (spec.samples_zoom || spec.has_symbols).then_some(data_zoom),
        };
        let update = source.tiles.update(&view, now_ns, &mut load, &mut uploader);
        source.complete = update.complete && geojson::settled(source);
        waiting_uploads |= update.waiting_uploads;
        if let Some(at) = update.next_retry_ns
            && online
        {
            deadline = Some(deadline.map_or(at, |d| d.min(at)));
        }
        source.tiles.forget_failed();
    }
    // Prefetched tiles get what the frame's upload budget has left once every view's tiles are up.
    for source in &mut state.sources {
        source.tiles.upload_prefetched(&mut uploader);
    }
    let state_fading = update_feature_state(state, ctx, arena, frame_time_ns);
    for snapshot in &state.snapshots {
        deadline = Some(deadline.map_or(snapshot.deadline_ns, |d| d.min(snapshot.deadline_ns)));
    }
    state.deadline_ns = deadline;
    state.moving = animating || waiting_uploads || fading || gliding || state_fading;
}

/// Shows the feature state changes made since the last frame, fading over each layer's transition; brings tiles built
/// before a change up to date as they arrive; and moves fades on to `now_ns`. Returns whether something is still
/// fading.
fn update_feature_state(state: &mut MapState, ctx: &GpuContext, arena: &GeometryArena, now_ns: u64) -> bool {
    let Some(style) = &state.style else { return false };
    let changes = std::mem::take(&mut state.state_changes);
    let document = style.style.document();
    let transition_ns = |key: u32| {
        let layer = style.layer(key).and_then(|layer| document.layers().get(layer.index as usize));
        layer.map_or(0, |layer| u64::from(document.layer_transition_ms(layer)) * 1_000_000)
    };
    let mut writer = GpuVertexWriter { ctx, arena };
    let none = level_core::state::StateTable::default();
    let mut fading = false;
    for (index, source) in state.sources.iter_mut().enumerate() {
        let Some(compiled) = style.sources.get(index) else { break };
        let states = state.feature_states.get(&compiled.id).map_or(&none, |s| &*s.table);
        let mut cx = Restyle { spec: &compiled.build, states, transition_ns: &transition_ns, now_ns, animate: true };
        if let Some(keys) = changes.get(&compiled.id) {
            for tile in source.tiles.ready_tiles_mut() {
                fading |= feature_state::restyle(tile, Some(keys), &cx, &mut writer);
            }
        }
        // A tile that has just arrived shows the state at once.
        cx.animate = false;
        for id in source.tiles.take_stale_state() {
            if let Some(tile) = source.tiles.ready_mut(id) {
                feature_state::restyle(tile, None, &cx, &mut writer);
            }
        }
        if state.state_fading || fading {
            for tile in source.tiles.ready_tiles_mut().filter(|tile| tile.state.is_fading()) {
                fading |= feature_state::advance(tile, now_ns, &mut writer);
            }
        }
    }
    state.state_fading = fading;
    fading
}

enum DrawOutcome {
    Presented {
        complete: bool,
    },
    /// No surface: only snapshots were waiting.
    Headless,
    Retry,
    Skipped,
    Lost,
}

/// What a frame shows, borrowed from a [`MapState`].
struct Scene<'a> {
    transform: &'a Transform,
    style: Option<&'a CompiledStyle>,
    /// The theme's palette, or a blend during a switch.
    palette: &'a Palette,
    sources: &'a [SourceState],
    background: Option<[f32; 4]>,
    pixel_ratio: f32,
    /// The frame's labels and icons, and the atlas pages they sample.
    symbols: &'a MapSymbols,
    atlases: &'a SymbolAtlases,
}

/// Frees built tiles beyond `max_bytes`, least recently used first across every map (the tiles each map shows stay),
/// then the GPU buffers of geometry pages left empty, keeping `spare_pages` of each kind for the tiles that load next.
/// Then reports what's left ([`Engine::memory`](crate::Engine::memory)).
fn free_tiles(
    maps: &mut BTreeMap<MapId, MapState>,
    arena: &mut GeometryArena,
    shared: &Shared,
    max_bytes: u64,
    spare_pages: usize,
) {
    use std::sync::atomic::Ordering::Relaxed;
    crate::tiles::evict(maps.values_mut().flat_map(|m| m.sources.iter_mut().map(|s| &mut s.tiles)), max_bytes);
    arena.trim(spare_pages);
    let tiles = maps.values().flat_map(|m| &m.sources).map(|s| s.tiles.ready_bytes()).sum();
    shared.tile_bytes.store(tiles, Relaxed);
    shared.geometry_bytes.store(arena.gpu_bytes(), Relaxed);
    shared.geometry_used.store(arena.allocator().used_bytes(), Relaxed);
}

/// Opens the GPU and builds the pipelines of Android surfaces, the compositor and snapshots, so a map's first frame
/// doesn't wait for shaders to compile (and a driver that can't compile them shows it before any map does).
fn start_gpu(options: &GpuOptions) -> Result<(GpuContext, Arc<Pipelines>), String> {
    match catch_unwind(|| GpuContext::new(options)) {
        Ok(Ok(ctx)) => match catch_unwind(AssertUnwindSafe(|| build_pipelines(&ctx, COLOR_FORMAT))) {
            Ok(pipelines) => Ok((ctx, pipelines)),
            Err(_) => Err("the GPU driver panicked building pipelines".into()),
        },
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("the GPU driver panicked during initialisation".into()),
    }
}

/// A file that exists while the engine does what a bad Vulkan driver crashes in: opening the GPU and compiling the
/// map's shaders, then presenting the first frame. Should the process die meanwhile, the file outlives it, and the
/// Android SDK uses OpenGL ES from then on (on that system version; docs/PLAN.md §4.9).
pub(crate) struct Canary {
    /// `{cache_dir}/vulkan.canary`; `None` without a cache folder.
    path: Option<std::path::PathBuf>,
    /// The first frame is still to be presented on Vulkan.
    presenting: bool,
}

impl Canary {
    pub(crate) const FILE: &'static str = "vulkan.canary";

    pub(crate) fn new(cache_dir: Option<&std::path::Path>) -> Self {
        Self { path: cache_dir.map(|dir| dir.join(Self::FILE)), presenting: false }
    }

    fn arm(&self) {
        if let Some(path) = &self.path
            && let Err(e) = std::fs::write(path, b"")
        {
            log::warn!("Vulkan canary not written ({}): {e}", path.display());
        }
    }

    fn disarm(&self) {
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Builds the pipelines for `format`, and keeps what the driver compiled for the next run (where it can).
fn build_pipelines(ctx: &GpuContext, format: wgpu::TextureFormat) -> Arc<Pipelines> {
    let started = clock::now_ns();
    let pipelines = Arc::new(Pipelines::new(ctx, format));
    let cached = if ctx.pipeline_cache().is_some() { ", through the pipeline cache" } else { "" };
    log::info!("pipelines for {format:?} built in {:.1} ms{cached}", (clock::now_ns() - started) as f64 / 1e6);
    if let Some(save) = ctx.pipeline_cache_save() {
        // File IO, off the GPU thread.
        let spawned = std::thread::Builder::new().name("level-pipelines".into()).spawn(move || {
            if let Err(e) = save.write() {
                log::warn!("pipeline cache not saved: {e}");
            }
        });
        if let Err(e) = spawned {
            log::warn!("pipeline cache not saved: {e}");
        }
    }
    pipelines
}

/// The renderer in `slot`, (re)created for `format`.
fn renderer_for<'r>(
    ctx: &GpuContext,
    pipelines: &mut HashMap<wgpu::TextureFormat, Arc<Pipelines>>,
    slot: &'r mut Option<MapRenderer>,
    format: wgpu::TextureFormat,
) -> &'r mut MapRenderer {
    if slot.as_ref().is_none_or(|r| r.pipelines().format() != format) {
        let pipelines = pipelines.entry(format).or_insert_with(|| build_pipelines(ctx, format)).clone();
        *slot = Some(MapRenderer::new(ctx, pipelines));
    }
    slot.as_mut().expect("created above")
}

fn draw(
    ctx: &GpuContext,
    arena: &mut GeometryArena,
    pipelines: &mut HashMap<wgpu::TextureFormat, Arc<Pipelines>>,
    atlases: &SymbolAtlases,
    state: &mut MapState,
    via: Via,
) -> DrawOutcome {
    let complete = state.is_complete();
    let MapState {
        target,
        renderer,
        pixel_ratio,
        background,
        transform,
        style,
        palette,
        sources,
        symbols,
        presented_host_frame,
        #[cfg(all(target_vendor = "apple", feature = "metal"))]
        metal_layer,
        #[cfg(all(target_vendor = "apple", feature = "metal"))]
        host_present,
        ..
    } = state;
    // Only Android's compositor and Metal layers show frames other than at once.
    #[cfg(not(any(all(target_os = "android", feature = "vulkan"), all(target_vendor = "apple", feature = "metal"))))]
    let _ = (via, presented_host_frame);
    let scene = Scene {
        transform,
        style: style.as_ref(),
        palette: palette.as_ref(),
        sources,
        background: *background,
        pixel_ratio: *pixel_ratio,
        symbols,
        atlases,
    };
    let mut encoder = ctx.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("level frame") });
    match target {
        None => DrawOutcome::Skipped,
        Some(Target::Swapchain(target)) => {
            // A host frame's drawable presents with the host's transaction, the map's own at once.
            #[cfg(all(target_vendor = "apple", feature = "metal"))]
            let to_host = matches!(via, Via::Host);
            #[cfg(all(target_vendor = "apple", feature = "metal"))]
            if let Some(layer) = metal_layer {
                layer.set_with_transaction(to_host);
            }
            let surface_frame = match target.acquire(ctx) {
                Acquired::Frame(frame) => frame,
                Acquired::Reconfigured => return DrawOutcome::Retry,
                Acquired::Skip => return DrawOutcome::Skipped,
                Acquired::Lost => return DrawOutcome::Lost,
            };
            let renderer = renderer_for(ctx, pipelines, renderer, target.format());
            encode(ctx, arena, renderer, &scene, &target.views(&surface_frame), &mut encoder);
            ctx.queue.submit([encoder.finish()]);
            #[cfg(all(target_vendor = "apple", feature = "metal"))]
            if to_host {
                *host_present = Some(crate::apple::HostPresent::new(surface_frame.into_texture(), ctx.queue.clone()));
                *presented_host_frame = true;
                return DrawOutcome::Presented { complete };
            }
            surface_frame.present(ctx);
            DrawOutcome::Presented { complete }
        }
        #[cfg(all(target_os = "android", feature = "vulkan"))]
        Some(Target::Compositor(compositor)) => {
            use crate::compositor::Present;

            let Some(frame) = compositor.frame(ctx) else { return DrawOutcome::Skipped };
            let renderer = renderer_for(ctx, pipelines, renderer, compositor.format());
            encode(ctx, arena, renderer, &scene, &compositor.views(&frame), &mut encoder);
            compositor.begin(&frame);
            ctx.queue.submit([encoder.finish()]);
            let present = match via {
                Via::Own => Present::Now,
                Via::Host(transaction) => {
                    *presented_host_frame = true;
                    Present::Into(transaction)
                }
            };
            compositor.present(frame, present);
            DrawOutcome::Presented { complete }
        }
    }
}

/// Answers the snapshots that are due: all of them once the map is complete, the rest at their deadlines.
fn serve_snapshots(
    ctx: &GpuContext,
    arena: &mut GeometryArena,
    pipelines: &mut HashMap<wgpu::TextureFormat, Arc<Pipelines>>,
    atlases: &SymbolAtlases,
    state: &mut MapState,
    now_ns: u64,
) {
    let complete = state.is_complete();
    if state.snapshots.is_empty() || (!complete && state.snapshots.iter().all(|s| now_ns < s.deadline_ns)) {
        return;
    }
    let image = render_snapshot(ctx, arena, pipelines, atlases, state);
    let (due, waiting): (Vec<_>, Vec<_>) =
        std::mem::take(&mut state.snapshots).into_iter().partition(|s| complete || now_ns >= s.deadline_ns);
    state.snapshots = waiting;
    for snapshot in due {
        let _ = snapshot.done.send(image.clone().map(|image| Snapshot { image, complete }));
    }
}

fn render_snapshot(
    ctx: &GpuContext,
    arena: &mut GeometryArena,
    pipelines: &mut HashMap<wgpu::TextureFormat, Arc<Pipelines>>,
    atlases: &SymbolAtlases,
    state: &mut MapState,
) -> Result<Image, String> {
    let MapState {
        snapshot_renderer, size, pixel_ratio, background, transform, style, palette, sources, symbols, ..
    } = state;
    let target = OffscreenTarget::new(ctx, size.0, size.1);
    let renderer = renderer_for(ctx, pipelines, snapshot_renderer, target.format());
    let scene = Scene {
        transform,
        style: style.as_ref(),
        palette: palette.as_ref(),
        sources,
        background: *background,
        pixel_ratio: *pixel_ratio,
        symbols,
        atlases,
    };
    let mut encoder =
        ctx.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("level snapshot") });
    encode(ctx, arena, renderer, &scene, &target.views(), &mut encoder);
    ctx.queue.submit([encoder.finish()]);
    target.read(ctx).map_err(|e| e.to_string())
}

/// Records one frame of `scene` into `views`.
fn encode(
    ctx: &GpuContext,
    arena: &GeometryArena,
    renderer: &mut MapRenderer,
    scene: &Scene<'_>,
    views: &FrameViews<'_>,
    encoder: &mut wgpu::CommandEncoder,
) {
    let Scene { transform, style, palette, sources, background, pixel_ratio, symbols, atlases } = *scene;
    let zoom = transform.camera().zoom;
    // Frame tiles, one clip group per source.
    let mut tiles: Vec<FrameTile> = Vec::new();
    let mut ready: Vec<&ReadyTile> = Vec::new();
    let mut groups: Vec<Range<u32>> = Vec::with_capacity(sources.len());
    for source in sources {
        let start = tiles.len() as u32;
        for (tile, built) in source.tiles.draw_list() {
            let offset = transform.tile_offset(tile);
            tiles.push(FrameTile {
                offset: [offset.x as f32, offset.y as f32],
                px_per_unit: transform.pixels_per_tile_unit(tile, TILE_EXTENT) as f32,
            });
            ready.push(built);
        }
        groups.push(start..tiles.len() as u32);
    }
    let colors: Vec<[f32; 4]> = palette.iter().map(|(_, color)| color.to_array()).collect();
    let mut layers: Vec<LayerDraw> = Vec::new();
    // Each draw's style layer, to place the labels' cuts.
    let mut layer_styles: Vec<u32> = Vec::new();
    let mut style_clear = None;
    if let Some(style) = style {
        for (i, layer) in style.layers.iter().enumerate() {
            if zoom < layer.min_zoom || zoom >= layer.max_zoom {
                continue;
            }
            let uniforms =
                |eval_zoom: Option<u8>| style.uniforms(layer, zoom, eval_zoom.map_or(zoom.floor(), f64::from), palette);
            let split = layer.samples_zoom;
            let mut push = |draw| {
                layers.push(draw);
                layer_styles.push(layer.index);
            };
            match layer.draw {
                DrawKind::Background => {
                    // The map's own background overrides the style's bottom one.
                    if i == 0 && background.is_some() {
                        continue;
                    }
                    let LayerUniforms::Background(color) = uniforms(None) else { continue };
                    // The bottom background is the clear colour when it's opaque.
                    if i == 0 && color[3] >= 1.0 {
                        style_clear = Some(color);
                    } else if color[3] > 0.0 {
                        push(LayerDraw::Background { color });
                    }
                }
                DrawKind::Fill { source, outline, .. } => {
                    let Some(group) = groups.get(source) else { continue };
                    for (eval_zoom, draws) in part_draws(&ready, group, layer.key, Part::Fill, split) {
                        if let LayerUniforms::Fill { fill, .. } = uniforms(eval_zoom) {
                            push(LayerDraw::Fill { group: source as u32, paint: fill, draws });
                        }
                    }
                    if outline.is_some() {
                        for (eval_zoom, draws) in part_draws(&ready, group, layer.key, Part::Outline, split) {
                            if let LayerUniforms::Fill { outline: Some(paint), .. } = uniforms(eval_zoom) {
                                push(LayerDraw::Line { group: source as u32, paint, draws });
                            }
                        }
                    }
                }
                DrawKind::Line { source, .. } => {
                    let Some(group) = groups.get(source) else { continue };
                    for (eval_zoom, draws) in part_draws(&ready, group, layer.key, Part::Line, split) {
                        if let LayerUniforms::Line(paint) = uniforms(eval_zoom) {
                            push(LayerDraw::Line { group: source as u32, paint, draws });
                        }
                    }
                }
                DrawKind::Circle { source, .. } => {
                    let Some(group) = groups.get(source) else { continue };
                    for (eval_zoom, draws) in part_draws(&ready, group, layer.key, Part::Circle, split) {
                        if let LayerUniforms::Circle(paint) = uniforms(eval_zoom) {
                            push(LayerDraw::Circle { group: source as u32, paint, draws });
                        }
                    }
                }
                // Drawn with the frame's symbols: after every layer, or before the first above them (cuts).
                DrawKind::Symbol { .. } => {}
            }
        }
    }
    let clear = background.or(style_clear).unwrap_or(DEFAULT_BACKGROUND);
    // Each cut's labels go before the first draw of its layer, or of a layer above it.
    let cuts: Vec<SymbolCut> = symbols
        .cuts
        .iter()
        .map(|cut| SymbolCut {
            layer: layer_styles.partition_point(|&style| style < cut.layer),
            boxes: cut.boxes,
            batches: cut.batches,
        })
        .collect();
    let frame = Frame {
        clear,
        pixel_ratio,
        world: transform.world_matrix(),
        palette: &colors,
        tiles: &tiles,
        groups: &groups,
        layers: &layers,
        symbols: (!symbols.batches.is_empty() || !symbols.boxes.is_empty() || !symbols.puck_parts.is_empty()).then(
            || SymbolFrame {
                atlases,
                viewport: [transform.viewport().width as f32, transform.viewport().height as f32],
                boxes: &symbols.boxes,
                quads: &symbols.quads,
                batches: &symbols.batches,
                below_puck: symbols.below_puck,
                cuts: &cuts,
                puck: &symbols.puck_parts,
            },
        ),
    };
    renderer.render(ctx, arena, encoder, views, &frame);
}

/// The draws of `part` of the style layer with key `layer` in the frame tiles `group` (whose builds are `ready`, by
/// frame tile).
///
/// When the layer's per-feature paint samples zoom (`split`), its blend factors depend on the zoom each tile was
/// built at, so the draws come in one list per evaluation zoom; otherwise in one list, keyed `None`.
fn part_draws<'a>(
    ready: &[&'a ReadyTile],
    group: &Range<u32>,
    layer: u32,
    part: Part,
    split: bool,
) -> Vec<(Option<u8>, Vec<TileDraw<'a>>)> {
    let mut lists: Vec<(Option<u8>, Vec<TileDraw<'a>>)> = Vec::new();
    for tile in group.clone() {
        let built = ready[tile as usize];
        let Some((mesh, range)) = built.part(layer, part) else { continue };
        let key = split.then_some(built.eval_zoom);
        let draw = TileDraw { tile, mesh, indices: range.indices.clone() };
        match lists.iter_mut().find(|(k, _)| *k == key) {
            Some((_, draws)) => draws.push(draw),
            None => lists.push((key, vec![draw])),
        }
    }
    lists
}
