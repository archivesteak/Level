//! Level map engine: the runtime and the public Rust API.
//!
//! An [`Engine`] is created once per process. It owns the GPU device, the worker threads and the caches. Each map view
//! on screen is a [`Map`] created from the engine. The design is in `docs/PLAN.md`.

pub mod cache;
pub mod clock;
mod control;
mod engine;
pub mod fetch;
mod gpu_thread;
mod loader;
mod markers;
mod resources;
mod source;
mod style;
mod surface;
mod symbols;
mod tiles;
pub mod worker;

pub use engine::{Engine, EngineConfig, Event, FrameClock, Map, MapId, MapTap, Snapshot, VsyncRequester, VsyncSink};
pub use fetch::{FetchCompletion, FetchRequest, FetchResult, Fetcher, RequestId};
pub use gpu_thread::geojson::GeoJson;
pub use level_geo::{
    Camera, CameraConstraints, ChangeReason, CubicBezier, DVec2, EaseOptions, Easing, EdgeInsets, FlyOptions,
    GestureConfig, GestureFlags, GesturePhase, LngLat, LngLatBounds, PlatformGesture, Pointer, Spring, TouchEvent,
    TouchHistory, TouchKind, Transition, ZoomLimitBehavior,
};
pub use level_render::{BackendChoice, FirstInstance, GpuOptions, Image};
pub use level_style::{Diagnostic, Severity, StyleError};
pub use level_text::{FontError, IconError, IconImage, VectorIcon, VectorPath, VectorStroke};
pub use markers::{Marker, MarkerContent, MarkerId, MarkerPlace};
pub use style::MapStyle;
pub use surface::{MetalLayer, RawSurface, SurfaceSource, WindowSurface};

/// The Level version, from Cargo.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
