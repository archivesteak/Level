//! Level map engine: the runtime and the public Rust API.
//!
//! An [`Engine`] is created once per process. It owns the GPU device, the worker threads and the caches. Each map view
//! on screen is a [`Map`] created from the engine. The design is in `docs/PLAN.md`.

#[cfg(all(target_vendor = "apple", feature = "metal"))]
mod apple;
pub mod cache;
pub mod clock;
#[cfg(all(target_os = "android", feature = "vulkan"))]
mod compositor;
mod control;
mod engine;
mod feature_state;
pub mod fetch;
mod gpu_thread;
#[cfg(all(target_os = "android", feature = "vulkan"))]
mod icon_surface;
mod loader;
mod location;
mod markers;
#[cfg(target_os = "android")]
mod ndk;
pub mod query;
mod resources;
mod source;
mod style;
mod surface;
mod symbols;
mod tiles;
#[cfg(all(target_os = "android", feature = "vulkan"))]
mod vk_interop;
pub mod worker;

#[cfg(all(target_os = "android", feature = "vulkan"))]
pub use compositor::HostTransaction;
#[cfg(any(all(target_os = "android", feature = "vulkan"), all(target_vendor = "apple", feature = "metal")))]
pub use engine::HostFrame;
pub use engine::{
    DEFAULT_TILE_CACHE_BYTES, Engine, EngineConfig, Event, FrameClock, HostFrameResult, Map, MapId, MapTap, MemoryUse,
    Snapshot, TileBuilds, VsyncRequester, VsyncSink,
};
pub use feature_state::StateJson;
pub use fetch::{FetchCompletion, FetchRequest, FetchResult, Fetcher, RequestId};
pub use gpu_thread::MAX_ACCESSIBLE_FEATURES;
pub use gpu_thread::geojson::GeoJson;
#[cfg(all(target_os = "android", feature = "vulkan"))]
pub use icon_surface::{IconSurface, IconSurfaceError};
pub use level_core::geojson::FeatureId;
pub use level_geo::{
    Camera, CameraConstraints, ChangeReason, CubicBezier, DVec2, EaseOptions, Easing, EdgeInsets, FlyOptions,
    GestureConfig, GestureFlags, GesturePhase, LngLat, LngLatBounds, PlatformGesture, Pointer, Spring, TouchEvent,
    TouchHistory, TouchKind, Transition, ZoomLimitBehavior,
};
pub use level_render::{BackendChoice, FirstInstance, GpuOptions, Image};
pub use level_style::{Diagnostic, Severity, StyleChange, StyleError};
pub use level_text::{FontError, IconError, IconImage, VectorIcon, VectorPath, VectorStroke};
pub use location::{GLIDE_NS, Location, PuckStyle};
pub use markers::{Marker, MarkerContent, MarkerId, MarkerPlace};
pub use query::{AccessibleFeature, QueryRegion, RenderedFeature};
pub use style::MapStyle;
pub use surface::{MetalLayer, RawSurface, SurfaceSource, WindowSurface};

/// The Level version, from Cargo.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
