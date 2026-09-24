//! Level map engine: the runtime and the public Rust API.
//!
//! An [`Engine`] is created once per process. It owns the GPU device, the worker threads and the caches.
//! Each map view on screen is a `Map` created from the engine.

/// The Level version, from Cargo.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
